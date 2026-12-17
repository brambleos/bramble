use std::collections::BTreeMap;
use std::time::Instant;

use crate::block::Mem;
use crate::fs::bfs::{self, Bfs, Dev, ROOT_INO};
use crate::fs::{Error, FileSystem, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::suites::Report;
use crate::util::Rng;

#[path = "growtest.rs"]
pub mod growtest;

const NAMES: [&str; 10] = ["a", "b", "notes.txt", "photo.jpg", "src", "lib", "x", "Read Me", "data.bin", "z"];

#[derive(Clone, Default, PartialEq, Debug)]
struct Model {
    dirs: BTreeMap<u64, BTreeMap<String, u64>>,
    files: BTreeMap<u64, Vec<u8>>,
    links: BTreeMap<u64, String>,
    modes: BTreeMap<u64, u32>,
    parents: BTreeMap<u64, u64>,
}

impl Model {
    fn new() -> Self {
        let mut m = Model::default();
        m.dirs.insert(ROOT_INO, BTreeMap::new());
        m.modes.insert(ROOT_INO, S_IFDIR | 0o755);
        m
    }

    fn nlink(&self, ino: u64) -> u32 {
        if let Some(d) = self.dirs.get(&ino) {
            return 2 + d.values().filter(|c| self.dirs.contains_key(c)).count() as u32;
        }
        self.dirs.values().flat_map(|d| d.values()).filter(|&&c| c == ino).count() as u32
    }

    fn inside(&self, mut dir: u64, ancestor: u64) -> bool {
        for _ in 0..10_000 {
            if dir == ancestor {
                return true;
            }
            if dir == ROOT_INO {
                return false;
            }
            dir = self.parents[&dir];
        }
        true
    }

    fn drop_if_unlinked(&mut self, ino: u64) {
        if !self.dirs.contains_key(&ino) && self.nlink(ino) == 0 {
            self.files.remove(&ino);
            self.links.remove(&ino);
            self.modes.remove(&ino);
        }
    }
}

fn mem_dev(blocks_4k: u64) -> (Mem, Dev) {
    let mem = Mem::new(vec![0u8; (blocks_4k * 4096) as usize], 512);
    let dev = Dev::new(mem.handle(), &[(0, blocks_4k * 8)]).expect("device");
    (mem, dev)
}

fn reopen(mem: &Mem) -> Result<Bfs, String> {
    let dev = Dev::new(mem.handle(), &[(0, mem.data().len() as u64 / 512)]).map_err(|e| e.text().to_string())?;
    Bfs::open(dev, false).map_err(|e| format!("mount failed: {}", e.text()))
}

fn read_all(fs: &mut Bfs, ino: u64, rng: &mut Rng) -> Result<Vec<u8>, String> {
    let size = fs.meta(ino).map_err(|e| e.text().to_string())?.size as usize;
    let mut out = vec![0u8; size];
    let mut at = 0;
    while at < size {
        let n = (1 + rng.below(70_000) as usize).min(size - at);
        let got = fs.read(ino, at as u64, &mut out[at..at + n]).map_err(|e| format!("read {ino} at {at}: {}", e.text()))?;
        if got != n {
            return Err(format!("short read of {ino} at {at}: {got} of {n}"));
        }
        at += n;
    }
    Ok(out)
}

fn compare(fs: &mut Bfs, m: &Model, rng: &mut Rng) -> Result<(), String> {
    for (dir, want) in &m.dirs {
        let mut got: BTreeMap<String, u64> = BTreeMap::new();
        for (name, ino) in fs.list(*dir).map_err(|e| format!("list {dir}: {}", e.text()))? {
            if got.insert(name.clone(), ino).is_some() {
                return Err(format!("{name} listed twice in {dir}"));
            }
        }
        if &got != want {
            return Err(format!("directory {dir}: has {got:?}, expected {want:?}"));
        }
        for (name, ino) in want {
            if fs.lookup(*dir, name).map_err(|e| format!("lookup {name}: {}", e.text()))? != *ino {
                return Err(format!("lookup {name} in {dir} found the wrong inode"));
            }
        }
    }
    for (ino, mode) in &m.modes {
        let meta = fs.meta(*ino).map_err(|e| format!("meta {ino}: {}", e.text()))?;
        let p = meta.posix.ok_or("no posix metadata")?;
        if p.mode != *mode {
            return Err(format!("inode {ino} mode {:o}, expected {:o}", p.mode, mode));
        }
        if p.nlink != m.nlink(*ino) {
            return Err(format!("inode {ino} nlink {}, expected {}", p.nlink, m.nlink(*ino)));
        }
    }
    for (ino, data) in &m.files {
        let got = read_all(fs, *ino, rng)?;
        if &got != data {
            let at = got.iter().zip(data).position(|(a, b)| a != b).unwrap_or(got.len().min(data.len()));
            return Err(format!("file {ino} differs at byte {at} (size {} vs {})", got.len(), data.len()));
        }
    }
    for (ino, target) in &m.links {
        let got = fs.readlink(*ino).map_err(|e| format!("readlink {ino}: {}", e.text()))?;
        if &got != target {
            return Err(format!("link {ino} points to {got}, expected {target}"));
        }
    }
    Ok(())
}

fn kind_matches(r: Result<(), Error>, want: &mut Result<(), Error>) -> Result<(), String> {
    if r == Err(Error::NoSpace) {
        *want = Err(Error::NoSpace);
        return Ok(());
    }
    match (&r, &*want) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(a), Err(b)) if a == b => Ok(()),
        _ => Err(format!("got {r:?}, expected {want:?}")),
    }
}

fn step(fs: &mut Bfs, m: &mut Model, rng: &mut Rng, big: bool) -> Result<String, String> {
    let dirs: Vec<u64> = m.dirs.keys().copied().collect();
    let dir = *rng.pick(&dirs);
    let name = (*rng.pick(&NAMES)).to_string();
    let files: Vec<u64> = m.files.keys().copied().collect();
    let entries: Vec<(u64, String, u64)> = m.dirs.iter().flat_map(|(d, l)| l.iter().map(move |(n, i)| (*d, n.clone(), *i))).collect();
    let op = rng.below(100);
    let exists = m.dirs[&dir].contains_key(&name);
    let what;
    match op {
        0..=14 => {
            what = format!("create {name} in {dir}");
            match fs.create(dir, &name, false) {
                Ok(ino) if !exists => {
                    m.dirs.get_mut(&dir).unwrap().insert(name, ino);
                    m.files.insert(ino, Vec::new());
                    m.modes.insert(ino, S_IFREG | 0o644);
                }
                Err(Error::Exists) if exists => {}
                Err(Error::NoSpace) => {}
                r => return Err(format!("{what}: {r:?}")),
            }
        }
        15..=21 => {
            what = format!("mkdir {name} in {dir}");
            match fs.create(dir, &name, true) {
                Ok(ino) if !exists => {
                    m.dirs.get_mut(&dir).unwrap().insert(name, ino);
                    m.dirs.insert(ino, BTreeMap::new());
                    m.modes.insert(ino, S_IFDIR | 0o755);
                    m.parents.insert(ino, dir);
                }
                Err(Error::Exists) if exists => {}
                Err(Error::NoSpace) => {}
                r => return Err(format!("{what}: {r:?}")),
            }
        }
        22..=51 if !files.is_empty() => {
            let ino = *rng.pick(&files);
            let size = m.files[&ino].len() as u64;
            let off = match rng.below(4) {
                0 => size,
                1 => 0,
                _ => rng.below(size + 9000),
            };
            let len = match rng.below(10) {
                0 if big => 100_000 + rng.below(400_000),
                0..=2 => rng.below(4096 * 3) + 1,
                3 => 4096,
                _ => rng.below(300) + 1,
            } as usize;
            let data = rng.bytes(len);
            what = format!("write {len} at {off} in {ino}");
            let n = match fs.write(ino, off, &data) {
                Ok(n) => n,
                Err(Error::NoSpace) => 0,
                Err(e) => return Err(format!("{what}: {}", e.text())),
            };
            if n > len || (n < len && fs.usage().map(|u| u.1).unwrap_or(0) > (len as u64) * 2 + (1 << 20)) {
                return Err(format!("{what}: wrote {n} with room left"));
            }
            if n > 0 {
                let f = m.files.get_mut(&ino).unwrap();
                if f.len() < off as usize + n {
                    f.resize(off as usize + n, 0);
                }
                f[off as usize..off as usize + n].copy_from_slice(&data[..n]);
            }
        }
        52..=59 if !files.is_empty() => {
            let ino = *rng.pick(&files);
            let size = m.files[&ino].len() as u64;
            let to = if rng.below(3) == 0 { 0 } else { rng.below(size + 20_000) };
            what = format!("truncate {ino} to {to}");
            match fs.truncate(ino, to) {
                Ok(()) => m.files.get_mut(&ino).unwrap().resize(to as usize, 0),
                Err(Error::NoSpace) => {}
                Err(e) => return Err(format!("{what}: {}", e.text())),
            }
        }
        60..=71 if !entries.is_empty() => {
            let (d, n, ino) = rng.pick(&entries).clone();
            what = format!("remove {n} from {d}");
            let mut want = match m.dirs.get(&ino) {
                Some(l) if !l.is_empty() => Err(Error::NotEmpty),
                _ => Ok(()),
            };
            kind_matches(fs.remove(d, &n), &mut want).map_err(|e| format!("{what}: {e}"))?;
            if want.is_ok() {
                m.dirs.get_mut(&d).unwrap().remove(&n);
                if m.dirs.remove(&ino).is_some() {
                    m.modes.remove(&ino);
                    m.parents.remove(&ino);
                } else {
                    m.drop_if_unlinked(ino);
                }
            }
        }
        72..=83 if !entries.is_empty() => {
            let (d, n, ino) = rng.pick(&entries).clone();
            let to = dir;
            what = format!("rename {n} in {d} to {name} in {to}");
            let src_dir = m.dirs.contains_key(&ino);
            let target = m.dirs[&to].get(&name).copied();
            let mut want = if src_dir && to != d && m.inside(to, ino) {
                Err(Error::InvalidName)
            } else {
                match target {
                    Some(t) if t == ino => Ok(()),
                    Some(t) if m.dirs.contains_key(&t) && !src_dir => Err(Error::IsDirectory),
                    Some(t) if !m.dirs.contains_key(&t) && src_dir => Err(Error::NotDirectory),
                    Some(t) if m.dirs.get(&t).is_some_and(|l| !l.is_empty()) => Err(Error::NotEmpty),
                    _ => Ok(()),
                }
            };
            kind_matches(fs.rename(d, &n, to, &name), &mut want).map_err(|e| format!("{what}: {e}"))?;
            if want.is_ok() && target != Some(ino) {
                if let Some(t) = target {
                    m.dirs.get_mut(&to).unwrap().remove(&name);
                    if m.dirs.remove(&t).is_some() {
                        m.modes.remove(&t);
                        m.parents.remove(&t);
                    } else {
                        m.drop_if_unlinked(t);
                    }
                }
                m.dirs.get_mut(&d).unwrap().remove(&n);
                m.dirs.get_mut(&to).unwrap().insert(name, ino);
                if src_dir {
                    m.parents.insert(ino, to);
                }
            }
        }
        84..=88 if !files.is_empty() => {
            let ino = *rng.pick(&files);
            what = format!("link {ino} as {name} in {dir}");
            let mut want = if exists { Err(Error::Exists) } else { Ok(()) };
            kind_matches(fs.link(ino, dir, &name), &mut want).map_err(|e| format!("{what}: {e}"))?;
            if want.is_ok() {
                m.dirs.get_mut(&dir).unwrap().insert(name, ino);
            }
        }
        89..=92 => {
            let target = format!("../{}/{}", rng.below(100), "x".repeat(rng.below(300) as usize));
            what = format!("symlink {name} in {dir}");
            match fs.symlink(dir, &name, &target, 1000, 1000) {
                Ok(ino) if !exists => {
                    m.dirs.get_mut(&dir).unwrap().insert(name, ino);
                    m.links.insert(ino, target);
                    m.modes.insert(ino, S_IFLNK | 0o777);
                }
                Err(Error::Exists) if exists => {}
                Err(Error::NoSpace) => {}
                r => return Err(format!("{what}: {r:?}")),
            }
        }
        93..=96 if !entries.is_empty() => {
            let (_, _, ino) = rng.pick(&entries).clone();
            let mode = rng.below(0o7777) as u32;
            what = format!("chmod {ino} {mode:o}");
            match fs.set_mode(ino, mode) {
                Ok(()) => {
                    let old = m.modes[&ino];
                    m.modes.insert(ino, (old & S_IFMT) | mode);
                }
                Err(Error::NoSpace) => {}
                Err(e) => return Err(format!("{what}: {}", e.text())),
            }
        }
        _ => {
            what = String::from("commit");
            fs.commit().map_err(|e| format!("commit: {}", e.text()))?;
        }
    }
    Ok(what)
}

fn random_ops(rep: &mut Report, seed: u64, ops: usize, blocks: u64) {
    let (mem, dev) = mem_dev(blocks);
    bfs::format(&dev, "test").expect("format");
    let mut fs = reopen(&mem).expect("first mount");
    let mut m = Model::new();
    let mut rng = Rng(seed);
    let mut last = String::new();
    for i in 0..ops {
        match step(&mut fs, &mut m, &mut rng, true) {
            Ok(w) => last = w,
            Err(e) => {
                rep.bad(&format!("bramblefs random ops seed {seed:#x}"), &format!("step {i}: {e} (after {last})"));
                return;
            }
        }
        if i % 97 == 0
            && let Err(e) = fs.check()
        {
            rep.bad(&format!("bramblefs random ops seed {seed:#x}"), &format!("check after step {i} ({last}): {e}"));
            return;
        }
        if i % 301 == 300 {
            if let Err(e) = fs.commit() {
                rep.bad("bramblefs commit", e.text());
                return;
            }
            drop(fs);
            fs = match reopen(&mem) {
                Ok(f) => f,
                Err(e) => {
                    rep.bad(&format!("bramblefs reopen seed {seed:#x}"), &e);
                    return;
                }
            };
            if let Err(e) = compare(&mut fs, &m, &mut rng).and_then(|_| fs.check().map(|_| ())) {
                rep.bad(&format!("bramblefs reopen seed {seed:#x}"), &format!("after step {i}: {e}"));
                return;
            }
        }
    }
    let _ = fs.commit();
    drop(fs);
    let mut fs = reopen(&mem).expect("final mount");
    match compare(&mut fs, &m, &mut rng).and_then(|_| fs.check()) {
        Ok(s) => rep.ok(&format!("bramblefs random ops seed {seed:#x}: {ops} operations, remounts match the model ({s})")),
        Err(e) => rep.bad(&format!("bramblefs final seed {seed:#x}"), &e),
    }
}

fn kept_open(rep: &mut Report) {
    let (mem, dev) = mem_dev(4096);
    bfs::format(&dev, "kept").expect("format");
    let e = |x: Error| x.text().to_string();
    let run = || -> Result<String, String> {
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 4096) as u8).collect();
        let mut fs = reopen(&mem)?;
        let free = fs.free_blocks();
        let a = fs.create(ROOT_INO, "a", false).map_err(e)?;
        let b = fs.create(ROOT_INO, "b", false).map_err(e)?;
        for ino in [a, b] {
            fs.write(ino, 0, &data).map_err(e)?;
        }
        fs.commit().map_err(e)?;
        for name in ["a", "b"] {
            if !fs.unlink_kept(ROOT_INO, name).map_err(e)? {
                return Err(format!("{name} still had a link after its only name went"));
            }
        }
        fs.write(a, data.len() as u64, b"tail").map_err(e)?;
        fs.truncate(b, 100_000).map_err(e)?;
        fs.commit().map_err(e)?;
        fs.check()?;
        let mut back = vec![0u8; data.len() + 4];
        if fs.read(a, 0, &mut back).map_err(e)? != back.len() || back[..data.len()] != data[..] || &back[data.len()..] != b"tail" {
            return Err("the unlinked file lost its contents".into());
        }
        if fs.meta(b).map_err(e)?.size != 100_000 {
            return Err("the unlinked file did not shrink".into());
        }
        if !fs.list(ROOT_INO).map_err(e)?.is_empty() {
            return Err("an unlinked name is still listed".into());
        }
        fs.drop_kept(a).map_err(e)?;
        fs.commit().map_err(e)?;
        fs.check()?;
        drop(fs);
        let mut fs = reopen(&mem)?;
        fs.check()?;
        if fs.meta(b).is_ok() {
            return Err("the file still open at the cut came back".into());
        }
        if fs.free_blocks() + 4 < free {
            return Err(format!("{} blocks did not come back", free - fs.free_blocks()));
        }
        Ok(format!("{} of {free} blocks free again", fs.free_blocks()))
    };
    match run() {
        Ok(how) => rep.ok(&format!("bramblefs unlinked open files keep their data, shrink, go on close and after a cut ({how})")),
        Err(why) => rep.bad("bramblefs unlinked open files", &why),
    }
}

fn writes(mem: &Mem) -> u64 {
    mem.0.lock().unwrap().writes
}

fn power_cuts(rep: &mut Report, seed: u64, rounds: usize, per_round: usize) {
    let (mem, dev) = mem_dev(4096);
    bfs::format(&dev, "cut").expect("format");
    let mut m = Model::new();
    let mut rng = Rng(seed);
    let mut cuts = 0;
    let mut newer = 0;
    for round in 0..rounds {
        let base = mem.data();
        let ops_seed = rng.next();
        let w0 = writes(&mem);
        let mut snaps = vec![m.clone()];
        let mut starts = Vec::new();
        let mut durable: Vec<(u64, usize)> = Vec::new();
        {
            let mut fs = reopen(&mem).expect("mount");
            let mut cur = m.clone();
            let mut r = Rng(ops_seed);
            for i in 0..per_round {
                starts.push(writes(&mem) - w0);
                let before = writes(&mem);
                match step(&mut fs, &mut cur, &mut r, false) {
                    Ok(w) if w == "commit" && writes(&mem) > before => durable.push((writes(&mem) - w0 - 1, i + 1)),
                    Ok(_) => {}
                    Err(e) => {
                        rep.bad("bramblefs power dry run", &e);
                        return;
                    }
                }
                snaps.push(cur.clone());
            }
            let before = writes(&mem);
            if let Err(e) = fs.commit() {
                rep.bad("bramblefs power dry run commit", e.text());
                return;
            }
            if writes(&mem) > before {
                durable.push((writes(&mem) - w0 - 1, per_round));
            }
        }
        let w = writes(&mem) - w0;
        let after = mem.data();
        let finalm = snaps[per_round].clone();
        let mut points: Vec<u64> = (0..w).collect();
        if points.len() > 60 {
            let mut keep: Vec<u64> = (0..6).chain(w.saturating_sub(6)..w).collect();
            for _ in 0..40 {
                keep.push(rng.below(w));
            }
            keep.sort_unstable();
            keep.dedup();
            points = keep;
        }
        for k in points {
            {
                let mut s = mem.0.lock().unwrap();
                s.data.copy_from_slice(&base);
                s.budget = Some(k);
                s.torn = rng.next();
                s.cut = false;
            }
            {
                let mut fs = match reopen(&mem) {
                    Ok(f) => f,
                    Err(e) => {
                        rep.bad("bramblefs power replay mount", &e);
                        return;
                    }
                };
                let mut r = Rng(ops_seed);
                let mut scratch = m.clone();
                for _ in 0..per_round {
                    if step(&mut fs, &mut scratch, &mut r, false).is_err() {
                        break;
                    }
                }
                let _ = fs.commit();
            }
            {
                let mut s = mem.0.lock().unwrap();
                s.budget = None;
                s.cut = false;
            }
            cuts += 1;
            let what = format!("bramblefs power cut round {round} write {k} of {w}");
            let mut fs = match reopen(&mem) {
                Ok(f) => f,
                Err(e) => {
                    rep.bad(&what, &e);
                    return;
                }
            };
            if let Err(e) = fs.check() {
                rep.bad(&what, &format!("check: {e}"));
                return;
            }
            let lo = durable.iter().filter(|d| d.0 < k).map(|d| d.1).max().unwrap_or(0);
            let hi = (1..=per_round).filter(|&j| starts[j - 1] <= k).max().unwrap_or(0);
            let mut found = None;
            let mut first_err = String::new();
            for j in (lo..=hi.max(lo)).rev() {
                match compare(&mut fs, &snaps[j], &mut rng) {
                    Ok(()) => {
                        found = Some(j);
                        break;
                    }
                    Err(e) if first_err.is_empty() => first_err = e,
                    Err(_) => {}
                }
            }
            let Some(j) = found else {
                rep.bad(&what, &format!("matches no state from step {lo} to {hi}: {first_err}"));
                return;
            };
            if j > lo {
                newer += 1;
            }
            let mut r2 = Rng(rng.next());
            let mut scratch = snaps[j].clone();
            for _ in 0..8 {
                if let Err(e) = step(&mut fs, &mut scratch, &mut r2, false) {
                    rep.bad(&format!("bramblefs work after cut round {round} write {k}"), &e);
                    return;
                }
            }
            if let Err(e) = fs.commit().map_err(|e| e.text().to_string()).and_then(|_| fs.check().map(|_| ())) {
                rep.bad(&format!("bramblefs commit after cut round {round} write {k}"), &e);
                return;
            }
        }
        mem.0.lock().unwrap().data.copy_from_slice(&after);
        m = finalm;
    }
    rep.ok(&format!("bramblefs power cuts seed {seed:#x}: {cuts} cuts over {rounds} rounds, every one mounted, checked clean and kept every finished sync ({newer} kept later automatic commits too)"));
}

fn corruption(rep: &mut Report, seed: u64, iters: usize) {
    let (mem, dev) = mem_dev(2048);
    bfs::format(&dev, "fuzz").expect("format");
    let mut m = Model::new();
    let mut rng = Rng(seed);
    {
        let mut fs = reopen(&mem).expect("mount");
        for _ in 0..400 {
            let _ = step(&mut fs, &mut m, &mut rng, false);
        }
        fs.commit().expect("commit");
    }
    let good = mem.data();
    let used: Vec<usize> = (0..good.len() / 4096).filter(|&b| good[b * 4096..(b + 1) * 4096].iter().any(|&x| x != 0)).collect();
    let mut detected = 0;
    let mut opened = 0;
    for _ in 0..iters {
        let mut bad = good.clone();
        let b = *rng.pick(&used);
        for _ in 0..1 + rng.below(4) {
            let at = b * 4096 + rng.below(4096) as usize;
            bad[at] ^= 1 << rng.below(8);
        }
        mem.0.lock().unwrap().data.copy_from_slice(&bad);
        let Ok(mut fs) = reopen(&mem) else {
            detected += 1;
            continue;
        };
        opened += 1;
        let r = compare(&mut fs, &m, &mut rng);
        let c = fs.check();
        if r.is_err() || c.is_err() {
            detected += 1;
        }
    }
    mem.0.lock().unwrap().data.copy_from_slice(&good);
    rep.ok(&format!("bramblefs corruption seed {seed:#x}: {iters} damaged images, no crash and no silent damage ({detected} caught, the rest hit blocks nothing reads; {opened} mounted)"));
}

fn bench(rep: &mut Report) {
    let (mem, dev) = mem_dev(65536);
    bfs::format(&dev, "bench").expect("format");
    let mut fs = reopen(&mem).expect("mount");
    let ino = fs.create(ROOT_INO, "big.bin", false).unwrap();
    let mut rng = Rng(7);
    let chunk = rng.bytes(64 << 10);
    let total = 64u64 << 20;
    let (w0, b0) = {
        let s = mem.0.lock().unwrap();
        (s.writes, s.wbytes)
    };
    let t = Instant::now();
    let mut off = 0;
    while off < total {
        fs.write(ino, off, &chunk).unwrap();
        off += chunk.len() as u64;
    }
    fs.commit().unwrap();
    let wt = t.elapsed();
    let (w1, b1) = {
        let s = mem.0.lock().unwrap();
        (s.writes, s.wbytes)
    };
    let t = Instant::now();
    let mut buf = vec![0u8; 256 << 10];
    let mut off = 0;
    while off < total {
        fs.read(ino, off, &mut buf).unwrap();
        off += buf.len() as u64;
    }
    let rt = t.elapsed();
    let small = Instant::now();
    let dir = fs.create(ROOT_INO, "many", true).unwrap();
    for i in 0..2000 {
        let f = fs.create(dir, &format!("file-{i}.txt"), false).unwrap();
        fs.write(f, 0, format!("hello {i}\n").as_bytes()).unwrap();
    }
    fs.commit().unwrap();
    let st = small.elapsed();
    let check = fs.check();
    let mb = total as f64 / (1 << 20) as f64;
    let amp = (b1 - b0) as f64 / total as f64;
    rep.check(
        &format!(
            "bramblefs speed in memory: write {:.0} MB/s in {} device writes ({amp:.3}x bytes), read {:.0} MB/s, 2000 small files in {} ms",
            mb / wt.as_secs_f64(),
            w1 - w0,
            mb / rt.as_secs_f64(),
            st.as_millis()
        ),
        check.map(|_| ()),
    );
}

fn crc(rep: &mut Report) {
    let v = b"123456789";
    let ok = bfs::crc32c(v) == 0xE306_9283 && bfs::crc32c_soft(v) == 0xE306_9283;
    let mut rng = Rng(3);
    let same = (0..200).all(|_| {
        let n = rng.below(5000) as usize;
        let d = rng.bytes(n);
        bfs::crc32c(&d) == bfs32c_table(&d)
    });
    // Every short length, and a slice that starts mid-buffer: the vector paths
    // take a bulk of 8-byte steps with a byte tail, so the tails and an odd
    // start are where they differ from the table.
    let buf = rng.bytes(4200);
    let lengths = (0..=260).chain([511, 512, 513, 1023, 1024, 4095, 4096, 4097]).all(|n| {
        (0..8).all(|off| {
            let d = &buf[off..off + n];
            bfs::crc32c(d) == bfs32c_table(d) && bfs::crc32c_soft(d) == bfs32c_table(d)
        })
    });
    // The seeded form - a seed in, no inversion out, which is how ext4 chains
    // its checksums - is what the table above and the ext4 suite both cover: the
    // suite mounts images e2fsprogs checksummed, writes its own metadata and has
    // e2fsck verify it, so a wrong CRC32C fails there in both directions.
    rep.check("bramblefs CRC32C (hardware and table agree, standard check value)", if ok && same && lengths { Ok(()) } else { Err(String::from("mismatch")) });
    let mb = 32u64 << 20;
    let big = rng.bytes(1 << 16);
    let mut h = std::hint::black_box(0u32);
    let t = std::time::Instant::now();
    for _ in 0..mb / big.len() as u64 {
        h = h.wrapping_mul(31).wrapping_add(bfs::crc32c(&big));
    }
    let hw = t.elapsed().as_secs_f64();
    let mut t2 = std::hint::black_box(0u32);
    let t = std::time::Instant::now();
    for _ in 0..mb / big.len() as u64 {
        t2 = t2.wrapping_mul(31).wrapping_add(bfs32c_table(&big));
    }
    let tab = t.elapsed().as_secs_f64();
    let gbps = |s: f64| (mb as f64 / (1 << 30) as f64) / s;
    rep.ok(&format!("CRC32C over {} MiB: {:0.1} GiB/s as compiled, {:0.1} GiB/s by table ({:0.1}x)", mb >> 20, gbps(hw), gbps(tab), tab / hw));
}

// CRC32C by table, the way the kernel does it when it has no instruction for it,
// so the host can compare the hardware path against the table on any machine and
// time the two.
static CRC32C_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut b = 0;
        while b < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
            b += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

#[allow(dead_code)]
fn crc32c_seed(seed: u32, data: &[u8]) -> u32 {
    let mut c = seed;
    for &b in data {
        c = CRC32C_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c
}

fn bfs32c_table(data: &[u8]) -> u32 {
    !crc32c_seed(!0u32, data)
}

fn on_fat(rep: &mut Report, work: &std::path::Path) {
    let what = "bramblefs inside a FAT32 file";
    let img = work.join("bfs-on-fat.img");
    if let Err(e) = crate::img::newfs_fat(&img, 32, 300, 512, Some(8), "BRAMBLE") {
        rep.bad(what, &e);
        return;
    }
    let raw = std::fs::read(&img).unwrap();
    let mem = Mem::new(raw, 512);
    let mut fat = match crate::fs::fat::mount(mem.handle(), 0, mem.data().len() as u64 / 512, false) {
        Ok(f) => f,
        Err(e) => return rep.bad(what, &format!("fat mount {e:?}")),
    };
    let keep = Rng(9).bytes(300_000);
    let root = fat.root();
    let dir = fat.create(root, "bramble", true).unwrap();
    let k = fat.create(dir, "keep.bin", false).unwrap();
    fat.write(k, 0, &keep).unwrap();
    let ino = match fat.reserve(dir, "system.bfs", 40 << 20) {
        Ok(i) => i,
        Err(e) => return rep.bad(what, &format!("reserve {e:?}")),
    };
    let ext = fat.extents(ino).unwrap();
    fat.sync().unwrap();
    let size = fat.meta(ino).unwrap().size;
    drop(fat);
    let dev = Dev::new(mem.handle(), &ext).unwrap();
    bfs::format(&dev, "store").unwrap();
    let mut fs = Bfs::open(dev.clone(), false).unwrap();
    let mut m = Model::new();
    let mut rng = Rng(77);
    for i in 0..1500 {
        if let Err(e) = step(&mut fs, &mut m, &mut rng, i % 5 == 0) {
            return rep.bad(what, &e);
        }
    }
    fs.commit().unwrap();
    drop(fs);
    let mut fs = Bfs::open(dev, false).unwrap();
    if let Err(e) = compare(&mut fs, &m, &mut rng).and_then(|_| fs.check().map(|_| ())) {
        return rep.bad(what, &e);
    }
    drop(fs);
    std::fs::write(&img, mem.data()).unwrap();
    if let Err(e) = crate::img::fsck(&img, false) {
        return rep.bad(what, &format!("fsck_msdos: {e}"));
    }
    let mut fat = crate::fs::fat::mount(mem.handle(), 0, mem.data().len() as u64 / 512, false).unwrap();
    let dir = fat.lookup(fat.root(), "bramble").unwrap();
    let k = fat.lookup(dir, "keep.bin").unwrap();
    let got = crate::util::read_all(&mut *fat, k, keep.len() as u64).unwrap();
    let ino = fat.lookup(dir, "system.bfs").unwrap();
    let same = fat.meta(ino).unwrap().size == size && fat.extents(ino).unwrap() == ext;
    rep.check(
        &format!("{what}: 40 MB preallocated in {} pieces, 1500 operations, fsck_msdos clean, neighbouring files untouched", ext.len()),
        if got == keep && same { Ok(()) } else { Err(String::from("the FAT side changed")) },
    );
}

pub fn make(img: &std::path::Path, label: &str) -> Result<String, String> {
    let dev = crate::block::FileDev::open(img, 512);
    let blocks = dev.blocks;
    let h = crate::block::Handle::new(Box::new(dev));
    let e = |x: Error| x.text().to_string();
    let d = Dev::new(h, &[(0, blocks)]).map_err(e)?;
    bfs::format(&d, label).map_err(e)?;
    let mut fs = Bfs::open(d, false).map_err(e)?;
    fs.sync().map_err(e)?;
    Ok(format!("{} MB bramblefs labelled {label}", (blocks * 512) >> 20))
}

pub fn check_store(img: &std::path::Path) -> Result<String, String> {
    let h = crate::block::Handle::new(Box::new(crate::block::FileDev::open(img, 512)));
    let p = crate::fs::part::scan(&h).first().cloned().ok_or("no partition")?;
    let mut fat = crate::fs::mount_any(h.clone(), p.start, p.blocks, true).map_err(|e| format!("mount: {e:?}"))?;
    let e = |x: Error| x.text().to_string();
    let dir = fat.lookup(fat.root(), "bramble").map_err(e)?;
    let ino = fat.lookup(dir, "system.bfs").map_err(e)?;
    let size = fat.meta(ino).map_err(e)?.size;
    let ext = fat.extents(ino).map_err(e)?;
    let dev = Dev::new(h, &ext).map_err(e)?;
    let mut fs = Bfs::open(dev, true).map_err(|x| format!("mount: {}", x.text()))?;
    let summary = fs.check()?;
    let mut lines = Vec::new();
    let mut stack = vec![(String::new(), ROOT_INO)];
    while let Some((path, dir)) = stack.pop() {
        for (name, ino) in fs.list(dir).map_err(e)? {
            let p = format!("{path}/{name}");
            let m = fs.meta(ino).map_err(e)?;
            let px = m.posix.unwrap_or_default();
            lines.push(format!("{:o} {}:{} {:>8} {p}", px.mode, px.uid, px.gid, m.size));
            if m.dir {
                stack.push((p, ino));
            }
        }
    }
    lines.sort_by(|a, b| a.rsplit(' ').next().cmp(&b.rsplit(' ').next()));
    Ok(format!("{} MB in {} pieces, {} blocks; {summary}\n{}", size >> 20, ext.len(), fs.blocks(), lines.join("\n")))
}

/// Read one file out of the store of a whole stick image, by path from the
/// store root (`root/slog.bin`). Returns the bytes.
pub fn get_store_file(img: &std::path::Path, name: &str) -> Result<Vec<u8>, String> {
    let h = crate::block::Handle::new(Box::new(crate::block::FileDev::open(img, 512)));
    let p = crate::fs::part::scan(&h).first().cloned().ok_or("no partition")?;
    let mut fat = crate::fs::mount_any(h.clone(), p.start, p.blocks, true).map_err(|e| format!("mount: {e:?}"))?;
    let e = |x: Error| x.text().to_string();
    let dir = fat.lookup(fat.root(), "bramble").map_err(e)?;
    let ino = fat.lookup(dir, "system.bfs").map_err(e)?;
    let ext = fat.extents(ino).map_err(e)?;
    let dev = Dev::new(h, &ext).map_err(e)?;
    let mut fs = Bfs::open(dev, true).map_err(|x| format!("mount: {}", x.text()))?;
    let mut ino = ROOT_INO;
    for part in name.split('/').filter(|s| !s.is_empty()) {
        let next = fs.lookup(ino, part).map_err(|x| format!("{name}: {}: {}", part, x.text()))?;
        let m = fs.meta(next).map_err(e)?;
        if m.dir {
            ino = next;
            continue;
        }
        let size = m.size;
        let mut out = vec![0u8; size as usize];
        let mut at = 0;
        while at < out.len() {
            let got = fs.read(next, at as u64, &mut out[at..]).map_err(e)?;
            if got == 0 {
                break;
            }
            at += got;
        }
        out.truncate(at);
        return Ok(out);
    }
    Err(format!("{name}: is a folder, not a file"))
}

pub fn suite(rep: &mut Report, quick: bool, work: &std::path::Path) {
    crc(rep);
    on_fat(rep, work);
    for seed in [0x1111_2222_3333_4444u64, 0xDEAD_BEEF_0000_0001, 0x0123_4567_89AB_CDEF] {
        random_ops(rep, seed, if quick { 1500 } else { 6000 }, 8192);
    }
    random_ops(rep, 0x5151_5151_0000_0007, if quick { 1500 } else { 4000 }, 600);
    kept_open(rep);
    power_cuts(rep, 0xC0FF_EE00_0000_0001, if quick { 4 } else { 12 }, 25);
    power_cuts(rep, 0xC0FF_EE00_0000_0002, if quick { 3 } else { 8 }, 60);
    corruption(rep, 0xBAD0_0000_0000_0001, if quick { 150 } else { 600 });
    bench(rep);
}
