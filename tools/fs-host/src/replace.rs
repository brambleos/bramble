use std::path::Path;

use crate::block::Mem;
use crate::fs::{Error, FileSystem};
use crate::img;
use crate::suites::{Report, mount_image};
use crate::util::{Item, Rng, Tree, fs_tree, sh, scratch};

const TARGET: &str = "config.txt";
const PART: &str = "config.txt.part";

fn writes(mem: &Mem) -> u64 {
    mem.0.lock().unwrap().writes
}

fn put(f: &mut dyn FileSystem, path: &str, data: Option<&[u8]>) -> Result<(), Error> {
    let mut dir = f.root();
    let parts: Vec<&str> = path.split('/').collect();
    for p in &parts[..parts.len() - 1] {
        dir = match f.lookup(dir, p) {
            Ok(i) => i,
            Err(Error::NotFound) => f.create(dir, p, true)?,
            Err(e) => return Err(e),
        };
    }
    let name = parts[parts.len() - 1];
    match data {
        None => {
            f.create(dir, name, true)?;
        }
        Some(d) => {
            let ino = f.create(dir, name, false)?;
            let mut at = 0;
            while at < d.len() {
                at += f.write(ino, at as u64, &d[at..])?;
            }
        }
    }
    Ok(())
}

fn swap(f: &mut dyn FileSystem, new: &[u8]) -> Result<(), Error> {
    let root = f.root();
    let ino = f.create(root, PART, false)?;
    let mut at = 0;
    while at < new.len() {
        at += f.write(ino, at as u64, &new[at..])?;
    }
    f.sync()?;
    f.replace(root, TARGET, PART)?;
    f.sync()
}

fn judge(got: &Tree, mine: &Tree, old: &[u8], new: &[u8]) -> Result<(), String> {
    for (k, v) in mine {
        if got.get(k) != Some(v) {
            return Err(format!("{k:?} changed"));
        }
    }
    let now = match got.get(TARGET) {
        Some(Item::File(d)) => d.as_slice(),
        _ => return Err(format!("{TARGET} is gone")),
    };
    if now != old && now != new {
        return Err(format!("{TARGET} holds {} bytes that are neither the old nor the new file", now.len()));
    }
    if now == new && got.contains_key(PART) {
        return Err(format!("{PART} is still there after {TARGET} changed"));
    }
    for k in got.keys() {
        if !mine.contains_key(k) && k != TARGET && k != PART {
            return Err(format!("unexpected {k:?}"));
        }
    }
    Ok(())
}

fn crossed(path: &Path) -> Option<String> {
    let (_, out) = sh("fsck_msdos", &["-n", path.to_str().unwrap()]);
    out.lines().find(|l| {
        let l = l.to_lowercase();
        l.contains("cross") || l.contains("size") && !l.contains("free")
    })
    .map(|l| l.trim().to_string())
}

pub fn suite(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "replace");
    let mut rng = Rng(0x5EED_0F_C0FF_1C);
    for (name, bits, mb) in [("fat32", 32, 40), ("fat16", 16, 16), ("fat12", 12, 4)] {
        let path = dir.join(format!("{name}.img"));
        if let Err(e) = img::newfs_fat(&path, bits, mb, 512, if bits == 32 { Some(1) } else { None }, "BOOT") {
            rep.bad(&format!("replace {name} image"), &e);
            continue;
        }
        let old: Vec<u8> = b"[all]\narm_64bit=1\ninitramfs bramble-firmware.cpio 0x20000000\n[pi3]\nkernel=bramble-pi3.img\n".to_vec();
        let mut new = b"[all]\narm_64bit=1\n[pi3]\nkernel=bramble-pi3-a.img\ninitramfs bramble-pi3-a.cpio 0x20000000\n".to_vec();
        new.extend(std::iter::repeat_n(b'#', 3000));
        let mut mine = Tree::new();
        mine.insert("bramble".into(), Item::Dir);
        mine.insert("bramble/home".into(), Item::Dir);
        mine.insert("bramble/home/notes.txt".into(), Item::File(rng.bytes(9_000)));
        mine.insert("My Notes.txt".into(), Item::File(b"keep me\n".to_vec()));
        mine.insert("bramble-pi3.img".into(), Item::File(rng.bytes(20_000)));
        mine.insert("bramble-firmware.cpio".into(), Item::File(rng.bytes(7_000)));
        let seeded = (|| -> Result<Vec<u8>, String> {
            let (mem, mut f) = mount_image(std::fs::read(&path).unwrap(), 512, true)?;
            put(&mut *f, TARGET, Some(&old)).map_err(|e| format!("{e:?}"))?;
            for (k, v) in &mine {
                put(&mut *f, k, if let Item::File(d) = v { Some(d) } else { None }).map_err(|e| format!("seed {k}: {e:?}"))?;
            }
            f.sync().map_err(|e| format!("{e:?}"))?;
            drop(f);
            Ok(mem.data())
        })();
        let seeded = match seeded {
            Ok(s) => s,
            Err(e) => {
                rep.bad(&format!("replace {name} seed"), &e);
                continue;
            }
        };
        let reference = (|| -> Result<u64, String> {
            let (mem, mut f) = mount_image(seeded.clone(), 512, true)?;
            let start = writes(&mem);
            swap(&mut *f, &new).map_err(|e| format!("replace: {e:?}"))?;
            let total = writes(&mem);
            let got = fs_tree(&mut *f).map_err(|e| format!("{e:?}"))?;
            if got.get(TARGET) != Some(&Item::File(new.clone())) || got.contains_key(PART) {
                return Err(String::from("the replace did not leave the new file alone in place"));
            }
            judge(&got, &mine, &old, &new)?;
            drop(f);
            let p = dir.join("after.img");
            std::fs::write(&p, mem.data()).unwrap();
            img::fsck(&p, false).map_err(|e| format!("fsck after replace: {e}"))?;
            let (_, mut f) = mount_image(mem.data(), 512, false)?;
            let again = fs_tree(&mut *f).map_err(|e| format!("{e:?}"))?;
            if again != got {
                return Err(String::from("a fresh mount sees something else"));
            }
            Ok(total - start + 1)
        })();
        let total = match reference {
            Ok(t) => {
                rep.ok(&format!("replace {name}: {TARGET} swapped for a {} byte file, fsck clean, personal files untouched", new.len()));
                t
            }
            Err(e) => {
                rep.bad(&format!("replace {name}"), &e);
                continue;
            }
        };
        let (mut cuts, mut bad, mut olds, mut news) = (0, 0, 0, 0);
        let mut st = crate::recover::Stats::default();
        for k in 0..total + 8 {
            for torn in [0u64, 1, rng.next()] {
                let mem = Mem::new(seeded.clone(), 512);
                {
                    let mut s = mem.0.lock().unwrap();
                    s.budget = Some(k);
                    s.torn = torn;
                }
                if let Ok((_, mut f)) = mount_image_on(&mem) {
                    let _ = swap(&mut *f, &new);
                }
                {
                    let mut s = mem.0.lock().unwrap();
                    s.budget = None;
                    s.cut = false;
                }
                cuts += 1;
                let data = mem.data();
                let res = mount_image(data.clone(), 512, false).and_then(|(_, mut f)| {
                    let got = fs_tree(&mut *f).map_err(|e| format!("walk after cut: {e:?}"))?;
                    judge(&got, &mine, &old, &new)?;
                    if got.get(TARGET) == Some(&Item::File(new.clone())) {
                        news += 1;
                    } else {
                        olds += 1;
                    }
                    Ok(())
                });
                let p = dir.join("cut.img");
                std::fs::write(&p, &data).unwrap();
                let res = res.and_then(|_| match crossed(&p) {
                    Some(l) => Err(format!("fsck_msdos: {l}")),
                    None => Ok(()),
                });
                let res = res.and_then(|_| if bits == 12 { Ok(()) } else { crate::recover::after_cut(data.clone(), 512, false, &|g| judge(g, &mine, &old, &new), &dir.join("rec.img"), &mut st, k % 4 == 0) });
                if let Err(e) = res {
                    bad += 1;
                    std::fs::write(dir.join(format!("{name}-cut-{k}-{torn}.img")), &data).unwrap();
                    rep.bad(&format!("replace {name} cut at write {k} (torn {torn})"), &e);
                }
            }
        }
        rep.check(
            &format!("replace {name}: {cuts} power cuts over {total} device writes: always the old or the new {TARGET} ({olds} old, {news} new), never cross-linked, personal files untouched, {} repaired by the check", st.fixed),
            if bad == 0 { Ok(()) } else { Err(format!("{bad} bad cut points")) },
        );
    }
}

/// The settings saved a stage at a time (`Save`), as the kernel does it between the passes of its
/// main loop, on a disk whose cache forgets a random part of what was not flushed. With `other`
/// somebody else writes to the volume between the stages.
fn staged(f: &mut dyn FileSystem, new: &[u8], other: bool) -> Result<usize, Error> {
    let root = f.root();
    let mut save = crate::fs::save::Save::new(TARGET, new.to_vec());
    let log = if other { Some(f.lookup(root, "log.txt")?) } else { None };
    for pass in 1..10_000usize {
        crate::block::poll();
        if let Some(ino) = log
            && pass < 40
        {
            f.write(ino, pass as u64 * 700, &[pass as u8; 700])?;
        }
        if save.go(f, root)? {
            return Ok(pass);
        }
    }
    panic!("a staged save never ended");
}

fn whole(got: &Tree, mine: &Tree, old: &[u8], new: &[u8]) -> Result<bool, String> {
    for (k, v) in mine.iter().filter(|(k, _)| k.as_str() != "log.txt") {
        if got.get(k) != Some(v) {
            return Err(format!("{k:?} changed"));
        }
    }
    let beside = format!("{TARGET}.new");
    match (got.get(TARGET), got.get(&beside)) {
        (Some(Item::File(d)), _) if d == new => Ok(true),
        (Some(Item::File(d)), _) if d == old => Ok(false),
        // As `load_saved`: a file that is not whole is passed over for the new one beside it.
        (_, Some(Item::File(d))) if d == new => Ok(true),
        (Some(Item::File(d)), _) => Err(format!("{TARGET} holds {} bytes that are neither the old nor the new file", d.len())),
        _ => Err(format!("{TARGET} is gone and {beside} is not whole")),
    }
}

pub fn save_suite(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "save");
    let mut rng = Rng(0x5A_7E_D5_E7);
    for (name, bits, mb) in [("fat32", 32, 40), ("fat16", 16, 16)] {
        let path = dir.join(format!("{name}.img"));
        if let Err(e) = img::newfs_fat(&path, bits, mb, 512, if bits == 32 { Some(1) } else { None }, "BOOT") {
            rep.bad(&format!("save {name} image"), &e);
            continue;
        }
        let (old, new) = (rng.bytes(1_900), rng.bytes(2_300));
        let mut mine = Tree::new();
        mine.insert("My Notes.txt".into(), Item::File(b"keep me\n".to_vec()));
        mine.insert("kernel.img".into(), Item::File(rng.bytes(20_000)));
        mine.insert("log.txt".into(), Item::File(vec![]));
        let (mem, mut f) = mount_image(std::fs::read(&path).unwrap(), 512, true).unwrap();
        put(&mut *f, TARGET, Some(&old)).unwrap();
        for (k, v) in &mine {
            put(&mut *f, k, if let Item::File(d) = v { Some(d) } else { None }).unwrap();
        }
        f.sync().unwrap();
        drop(f);
        let seeded = mem.data();
        for (how, stages, other) in [("in one go", false, false), ("in stages", true, false), ("in stages, others writing", true, true)] {
            let run = |f: &mut dyn FileSystem| -> Result<usize, Error> {
                let root = f.root();
                if stages { staged(f, &new, other) } else { crate::fs::save::write_whole(f, root, TARGET, &new).map(|()| 1) }
            };
            let (mem, mut f) = mount_image(seeded.clone(), 512, true).unwrap();
            let (w0, f0) = { let s = mem.0.lock().unwrap(); (s.writes, s.flushes) };
            let passes = match run(&mut *f) {
                Ok(p) => p,
                Err(e) => { rep.bad(&format!("save {name} {how}"), &format!("{e:?}")); continue }
            };
            let (total, flushes) = { let s = mem.0.lock().unwrap(); (s.writes - w0, s.flushes - f0) };
            let left = fs_tree(&mut *f).unwrap();
            let right = whole(&left, &mine, &old, &new).and_then(|n| if n && !left.contains_key(&format!("{TARGET}.new")) { Ok(()) } else { Err("the new file is not alone in place".into()) });
            f.sync().unwrap();
            drop(f);
            let p = dir.join("after.img");
            std::fs::write(&p, mem.data()).unwrap();
            let right = right.and_then(|()| img::fsck(&p, false).map(|_| ()).map_err(|e| format!("fsck: {e}")));
            rep.check(&format!("save {name} {how}: {total} writes, {flushes} flushes, {passes} passes, fsck clean"), right);
            let (mut cuts, mut bad, mut news) = (0, 0, 0);
            let mut st = crate::recover::Stats::default();
            for k in 0..total + 4 {
                for _ in 0..12 {
                    let mem = Mem::new(seeded.clone(), 512);
                    { let mut s = mem.0.lock().unwrap(); s.budget = Some(k); s.torn = rng.next(); s.cache = Some(Vec::new()); }
                    if let Ok((_, mut f)) = mount_image_on(&mem) {
                        let _ = run(&mut *f);
                    }
                    { let mut s = mem.0.lock().unwrap(); s.budget = None; s.cut = false; s.forget(|| rng.next() & 1 == 1); }
                    cuts += 1;
                    let data = mem.data();
                    let seen = |g: &Tree| whole(g, &mine, &old, &new).map(|_| ());
                    // What the next start does, before any check has run: it reads the file, or
                    // the new one beside it if that is whole. An unfinished file beside a good
                    // one may be unreadable until the check has been.
                    let res = mount_image(data.clone(), 512, false).and_then(|(_, mut f)| {
                        let mut got = Tree::new();
                        let root = f.root();
                        for n in [TARGET.to_string(), format!("{TARGET}.new")].into_iter().chain(mine.keys().cloned()) {
                            let Ok(ino) = f.lookup(root, &n) else { continue };
                            let len = f.meta(ino).map_err(|e| format!("{n}: {e:?}"))?.size as usize;
                            let (mut d, mut at) = (vec![0; len], 0);
                            while at < len {
                                match f.read(ino, at as u64, &mut d[at..]) {
                                    Ok(n) if n > 0 => at += n,
                                    _ => break,
                                }
                            }
                            d.truncate(at);
                            got.insert(n, Item::File(d));
                        }
                        news += usize::from(whole(&got, &mine, &old, &new)?);
                        Ok(())
                    });
                    let res = res.and_then(|()| crate::recover::after_cut(data.clone(), 512, false, &seen, &dir.join("rec.img"), &mut st, k % 4 == 0));
                    if let Err(e) = res {
                        bad += 1;
                        if bad <= 3 {
                            println!("  save {name} {how}: cut at write {k}: {e}");
                        }
                    }
                }
            }
            rep.check(&format!("save {name} {how}: {cuts} power cuts on a disk that forgets: the old or the new settings every time ({news} new), {} repaired by the check", st.fixed), if bad == 0 { Ok(()) } else { Err(format!("{bad} bad cut points")) });
        }
    }
}

fn mount_image_on(mem: &Mem) -> Result<((), Box<dyn FileSystem>), String> {
    let h = mem.handle();
    let p = crate::fs::part::scan(&h).first().cloned().ok_or("no partition")?;
    Ok(((), crate::fs::mount_any(h, p.start, p.blocks, false).map_err(|e| format!("mount: {e:?}"))?))
}
