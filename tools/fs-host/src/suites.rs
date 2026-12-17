use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::block::Mem;
use crate::ctx::Ctx;
use crate::fs::{self, Error, FileSystem, part};
use crate::img::{self, Attached};
use crate::util::{Item, Rng, Tree, diff, fs_tree, resolve, scratch, write_tree};

pub struct Report {
    pub pass: usize,
    pub fail: usize,
    pub lines: Vec<String>,
}

impl Report {
    pub fn new() -> Self {
        Report { pass: 0, fail: 0, lines: Vec::new() }
    }

    pub fn ok(&mut self, what: &str) {
        self.pass += 1;
        println!("  ok   {what}");
    }

    pub fn bad(&mut self, what: &str, why: &str) {
        self.fail += 1;
        let l = format!("  FAIL {what}: {why}");
        println!("{l}");
        self.lines.push(l);
    }

    pub fn check(&mut self, what: &str, r: Result<(), String>) {
        match r {
            Ok(()) => self.ok(what),
            Err(e) => self.bad(what, &e),
        }
    }
}

fn bs_of(path: &Path) -> usize {
    if path.to_string_lossy().contains("4k") { 4096 } else { 512 }
}

pub fn mount_image(data: Vec<u8>, bs: usize, rw: bool) -> Result<(Mem, Box<dyn FileSystem>), String> {
    let mem = Mem::new(data, bs);
    let h = mem.handle();
    let parts = part::scan(&h);
    let p = parts.first().ok_or("no partition")?.clone();
    let f = fs::mount_any(h, p.start, p.blocks, !rw).map_err(|e| format!("mount: {e:?}"))?;
    Ok((mem, f))
}

fn source(rng: &mut Rng, scale: usize) -> Tree {
    let mut t = Tree::new();
    t.insert("small".into(), Item::Dir);
    for (i, n) in [0usize, 1, 2, 511, 512, 513, 1023, 1024, 4095, 4096, 4097, 32767, 32768, 32769, 65536, 100_000].into_iter().enumerate() {
        t.insert(format!("small/s{i:02}_{n}.bin"), Item::File(rng.bytes(n)));
    }
    t.insert("big.bin".into(), Item::File(rng.bytes(scale << 20)));
    let mut p = String::from("deep");
    t.insert(p.clone(), Item::Dir);
    for i in 0..25 {
        p = format!("{p}/level {i:02}");
        t.insert(p.clone(), Item::Dir);
    }
    t.insert(format!("{p}/bottom.txt"), Item::File(b"bottom of the tree".to_vec()));
    t.insert("names".into(), Item::Dir);
    let long = "Long ".repeat(40) + "end.txt";
    for n in [
        "Zażółć gęślą jaźń.txt",
        "日本語のファイル名.txt",
        "emoji 😀🎉.txt",
        "Ünïcødé ÀÉÎÕÜ ŁŚĆŹŻ.txt",
        "readme.txt",
        "UPPER.TXT",
        "MiXeD.TxT",
        "with space.txt",
        ".hidden",
        "a.b.c.d",
        "semi;colon+[x]",
        &long,
    ] {
        t.insert(format!("names/{n}"), Item::File(n.as_bytes().to_vec()));
    }
    t.insert("empty dir".into(), Item::Dir);
    t.insert("many".into(), Item::Dir);
    for i in 0..(if scale == 0 { 150 } else { 600 }) {
        t.insert(format!("many/file number {i:04} with a long name.dat"), Item::File(rng.bytes(i % 700)));
    }
    t
}

fn seed(rng: &mut Rng, small: bool) -> Tree {
    let mut t = Tree::new();
    t.insert("docs".into(), Item::Dir);
    t.insert("docs/readme.txt".into(), Item::File(b"read me\n".to_vec()));
    t.insert("docs/Report 2026.pdf".into(), Item::File(rng.bytes(50_000)));
    t.insert("photos".into(), Item::Dir);
    t.insert("photos/holiday".into(), Item::Dir);
    t.insert("photos/IMG_0001.JPG".into(), Item::File(rng.bytes(200_000)));
    t.insert("photos/holiday/beach.jpg".into(), Item::File(rng.bytes(123_457)));
    t.insert("Zażółć.txt".into(), Item::File("zażółć".as_bytes().to_vec()));
    t.insert("big.bin".into(), Item::File(rng.bytes(if small { 300_000 } else { 2 << 20 })));
    t.insert("empty.txt".into(), Item::File(Vec::new()));
    t.insert("music".into(), Item::Dir);
    t
}

fn compare_mac(img: &Path, mp: &Path, want: &Tree, mtimes: &BTreeMap<String, u64>, utc: bool) -> Result<(), String> {
    let a = Attached::new(img, mp, true)?;
    let got = crate::util::host_check(&a.mp, want);
    let mut times = Ok(());
    for (p, t) in mtimes {
        let m = std::fs::metadata(a.mp.join(p)).map_err(|e| e.to_string())?;
        let host = m.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let expect = if utc { *t as i64 } else { *t as i64 - img::tz_offset(*t) };
        if (host - expect).abs() > 2 {
            times = Err(format!("{p}: macOS mtime {host}, want {expect}"));
        }
    }
    drop(a);
    got?;
    times
}

pub struct Kind {
    pub name: &'static str,
    pub path: PathBuf,
    pub bs: usize,
    pub exfat: bool,
    pub bits: u32,
    pub mac: bool,
}

pub fn make_images(work: &Path, rng: &mut Rng, rep: &mut Report, write: bool) -> Vec<Kind> {
    let dir = scratch(work, if write { "wimg" } else { "rimg" });
    let mp = work.join("mnt");
    let mut kinds = Vec::new();
    let specs: Vec<(&'static str, u32, u64, u32, Option<u32>)> = if write {
        vec![("fat12", 12, 8, 512, None), ("fat16", 16, 64, 512, None), ("fat32", 32, 128, 512, None), ("fat16-on-4k", 16, 64, 512, None), ("fat32-4ksec-4k", 32, 512, 4096, Some(1))]
    } else {
        vec![("fat12", 12, 8, 512, None), ("fat16", 16, 96, 512, None), ("fat32", 32, 256, 512, None), ("fat32-4ksec-4k", 32, 512, 4096, Some(1))]
    };
    for (name, bits, mb, sec, spc) in specs {
        let path = dir.join(format!("{name}.img"));
        let tree = if write { seed(rng, bits == 12) } else { source(rng, if bits == 12 { 0 } else if bits == 16 { 6 } else { 30 }) };
        let src = scratch(work, "src");
        write_tree(&src, &tree);
        let r = img::newfs_fat(&path, bits, mb, sec, spc, "BRAMBLE").and_then(|_| img::populate(&path, &mp, &src));
        let mac = match r {
            Ok(()) => true,
            Err(e) if sec == 4096 => {
                println!("  note {name}: macOS cannot populate ({}), using driver-only checks", e.lines().last().unwrap_or(""));
                img::newfs_fat(&path, bits, mb, sec, spc, "BRAMBLE").unwrap();
                let data = std::fs::read(&path).unwrap();
                let (mem, mut f) = mount_image(data, bs_of(&path), true).unwrap();
                fill_tree(&mut *f, &tree).unwrap();
                f.sync().unwrap();
                drop(f);
                std::fs::write(&path, mem.data()).unwrap();
                false
            }
            Err(e) => {
                rep.bad(&format!("image {name}"), &e);
                continue;
            }
        };
        let who = if mac { "macOS" } else { "the driver" };
        rep.check(&format!("{name}: fsck of the image {who} wrote"), img::fsck(&path, false));
        kinds.push(Kind { name, path, bs: bs_of(&dir.join(name)), exfat: false, bits, mac });
        if !write {
            check_read(&kinds.last().unwrap().path, bs_of(&dir.join(name)), &tree, rep, name, false, who);
        }
    }
    if write {
        for (name, mb, cs) in [("exfat", 128u64, 0u32), ("exfat-512", 48, 512), ("exfat-32k", 256, 32768)] {
            let path = dir.join(format!("{name}.img"));
            let tree = seed(rng, false);
            let src = scratch(work, "src");
            write_tree(&src, &tree);
            let made = if cs == 0 { img::hdi(&path, "ExFAT", "NONE", mb, "BRAMBLE") } else { img::newfs_exfat(&path, mb, cs, 1, "BRAMBLE") };
            if let Err(e) = made.and_then(|_| img::populate(&path, &mp, &src)) {
                rep.bad(&format!("image {name}"), &e);
                continue;
            }
            rep.check(&format!("{name}: fsck of the image macOS wrote"), img::fsck(&path, true));
            kinds.push(Kind { name, path, bs: 512, exfat: true, bits: 64, mac: true });
        }
    }
    if !write {
        for (name, fsname, layout, mb) in [
            ("exfat", "ExFAT", "NONE", 128),
            ("mbr-fat32", "MS-DOS FAT32", "MBRSPUD", 128),
            ("mbr-fat16", "MS-DOS FAT16", "MBRSPUD", 64),
            ("gpt-fat32", "MS-DOS FAT32", "GPTSPUD", 128),
            ("gpt-exfat", "ExFAT", "GPTSPUD", 128),
            ("mbr-exfat", "ExFAT", "MBRSPUD", 128),
        ] {
            let path = dir.join(format!("{name}.img"));
            let tree = source(rng, 8);
            let src = scratch(work, "src");
            write_tree(&src, &tree);
            if let Err(e) = img::hdi(&path, fsname, layout, mb, "BRAMBLE").and_then(|_| img::populate(&path, &mp, &src)) {
                rep.bad(&format!("image {name}"), &e);
                continue;
            }
            if layout == "NONE" {
                rep.check(&format!("{name}: fsck of the image macOS wrote"), img::fsck(&path, fsname == "ExFAT"));
            }
            check_read(&path, 512, &tree, rep, name, fsname == "ExFAT", "macOS");
            check_parts(&path, rep, name, layout, fsname);
        }
    }
    kinds
}

fn fill_tree(f: &mut dyn FileSystem, t: &Tree) -> Result<(), Error> {
    for (p, v) in t {
        let (d, n) = crate::util::split(p);
        let dir = resolve(f, d)?;
        let ino = f.create(dir, n, matches!(v, Item::Dir))?;
        if let Item::File(data) = v
            && !data.is_empty()
        {
            f.write(ino, 0, data)?;
        }
        f.sync()?;
    }
    Ok(())
}

fn check_parts(path: &Path, rep: &mut Report, name: &str, layout: &str, fsname: &str) {
    let data = std::fs::read(path).unwrap();
    let mem = Mem::new(data, 512);
    let parts = part::scan(&mem.handle());
    let kind = if fsname == "ExFAT" { part::PartKind::Exfat } else { part::PartKind::Fat };
    let r = match (layout, parts.as_slice()) {
        ("NONE", [p]) if p.index == 0 && p.kind == kind => Ok(()),
        ("MBRSPUD", [p]) if p.index == 1 && p.kind == kind => Ok(()),
        ("GPTSPUD", [p]) if p.index == 1 && p.kind == kind => Ok(()),
        _ => Err(format!("{parts:?}")),
    };
    rep.check(&format!("{name}: partition scan"), r);
}

fn check_read(path: &Path, bs: usize, tree: &Tree, rep: &mut Report, name: &str, exfat: bool, who: &str) {
    let data = std::fs::read(path).unwrap();
    let t0 = Instant::now();
    let r = mount_image(data, bs, false).and_then(|(_, mut f)| {
        if f.label() != "BRAMBLE" {
            return Err(format!("label {:?}", f.label()));
        }
        if f.kind() != if exfat { "exfat" } else { "vfat" } {
            return Err(format!("kind {}", f.kind()));
        }
        let mut got = fs_tree(&mut *f).map_err(|e| format!("walk: {e:?}"))?;
        // macOS 27+ drivers leave AppleDouble `._` shadows (and .DS_Store)
        // on FAT volumes; the model never names them, so ignore them.
        if who == "macOS" {
            got.retain(|p, _| !p.split('/').any(crate::util::hidden));
        }
        diff(tree, &got)?;
        lookups(&mut *f, tree)?;
        let (total, free) = f.usage().map_err(|e| format!("usage {e:?}"))?;
        if free >= total || total == 0 {
            return Err(format!("usage {total} {free}"));
        }
        Ok(())
    });
    rep.check(&format!("{name}: driver reads exactly what {who} wrote ({} entries, {:.0} ms)", tree.len(), t0.elapsed().as_secs_f64() * 1000.0), r);
}

fn lookups(f: &mut dyn FileSystem, tree: &Tree) -> Result<(), String> {
    for p in tree.keys() {
        let want = resolve(f, p).map_err(|e| format!("lookup {p}: {e:?}"))?;
        if p.chars().all(|c| (c as u32) < 0x180) {
            for v in [p.to_uppercase(), p.to_lowercase()] {
                if v.chars().any(|c| (c as u32) >= 0x180) {
                    continue;
                }
                let got = resolve(f, &v).map_err(|e| format!("case lookup {v}: {e:?}"))?;
                if got != want {
                    return Err(format!("case lookup {v} found another ino"));
                }
            }
        }
    }
    Ok(())
}

pub fn write_suite(work: &Path, kinds: &[Kind], rep: &mut Report, only: Option<&str>) {
    let mp = work.join("mnt");
    let out = scratch(work, "wout");
    for k in kinds {
        let base = std::fs::read(&k.path).unwrap();
        for (i, (name, f)) in crate::scen::ALL.iter().enumerate() {
            if only.is_some_and(|o| !name.contains(o)) {
                continue;
            }
            let what = format!("{}: {name}", k.name);
            let (mem, fsb) = match mount_image(base.clone(), k.bs, true) {
                Ok(x) => x,
                Err(e) => {
                    rep.bad(&what, &e);
                    continue;
                }
            };
            let mut c = Ctx { fs: fsb, model: Tree::new(), rng: Rng(0x9E37_79B9_7F4A_7C15 ^ i as u64), mtimes: BTreeMap::new(), bits: k.bits };
            c.model = match fs_tree(&mut *c.fs) {
                Ok(t) => t,
                Err(e) => {
                    rep.bad(&what, &format!("walk {e:?}"));
                    continue;
                }
            };
            let t0 = Instant::now();
            let r = f(&mut c).and_then(|_| c.sync());
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let model = std::mem::take(&mut c.model);
            let mtimes = std::mem::take(&mut c.mtimes);
            drop(c);
            if let Err(e) = r {
                rep.bad(&what, &e);
                continue;
            }
            let path = out.join(format!("{}-{name}.img", k.name));
            std::fs::write(&path, mem.data()).unwrap();
            let r = img::fsck(&path, k.exfat)
                .map_err(|e| format!("fsck: {e}"))
                .and_then(|_| {
                    let (_, mut f) = mount_image(mem.data(), k.bs, false)?;
                    let got = fs_tree(&mut *f).map_err(|e| format!("remount walk {e:?}"))?;
                    diff(&model, &got).map_err(|e| format!("remount: {e}"))?;
                    for (p, t) in &mtimes {
                        let ino = resolve(&mut *f, p).map_err(|e| format!("{p}: {e:?}"))?;
                        let m = f.meta(ino).map_err(|e| format!("{e:?}"))?;
                        if m.mtime != *t {
                            return Err(format!("{p}: remount mtime {} want {t}", m.mtime));
                        }
                    }
                    Ok(())
                })
                .and_then(|_| if k.mac { compare_mac(&path, &mp, &model, &mtimes, k.exfat).map_err(|e| format!("macOS view: {e}")) } else { Ok(()) });
            let how = if k.mac { "fsck + remount + macOS" } else { "fsck + remount" };
            let failed = r.is_err();
            rep.check(&format!("{what} ({ms:.0} ms; {how})"), r);
            if !failed {
                let _ = std::fs::remove_file(&path);
            }
        }
        if k.mac && only.is_none() {
            let r = mac_edits(k, &mp, &out);
            rep.check(&format!("{}: macOS edits a volume the driver wrote, the driver reads and writes it again", k.name), r);
        }
    }
}

fn mac_edits(k: &Kind, mp: &Path, out: &Path) -> Result<(), String> {
    let e = |x: Error| format!("{x:?}");
    let (mem, fsb) = mount_image(std::fs::read(&k.path).unwrap(), k.bs, true)?;
    let mut c = Ctx { fs: fsb, model: Tree::new(), rng: Rng(0x4D41_4321), mtimes: BTreeMap::new(), bits: k.bits };
    c.model = fs_tree(&mut *c.fs).map_err(e)?;
    let random = crate::scen::ALL.iter().find(|(n, _)| *n == "random-2").map(|(_, f)| *f).ok_or("no random-2")?;
    random(&mut c).and_then(|_| c.sync())?;
    let mut model = std::mem::take(&mut c.model);
    let mut rng = Rng(77);
    drop(c);
    let path = out.join(format!("{}-mac-edits.img", k.name));
    std::fs::write(&path, mem.data()).unwrap();
    {
        let a = Attached::new(&path, mp, false)?;
        let files: Vec<String> = model.iter().filter(|(_, v)| matches!(v, Item::File(_))).map(|(p, _)| p.clone()).collect();
        if files.len() < 3 {
            return Err("too few files".into());
        }
        let io = |x: std::io::Error| x.to_string();
        let add = rng.bytes(23_456);
        let mut f = std::fs::OpenOptions::new().append(true).open(a.mp.join(&files[0])).map_err(io)?;
        std::io::Write::write_all(&mut f, &add).map_err(io)?;
        drop(f);
        if let Some(Item::File(v)) = model.get_mut(&files[0]) {
            v.extend_from_slice(&add);
        }
        std::fs::remove_file(a.mp.join(&files[1])).map_err(io)?;
        model.remove(&files[1]);
        std::fs::rename(a.mp.join(&files[2]), a.mp.join("renamed by macOS.bin")).map_err(io)?;
        let v = model.remove(&files[2]).unwrap();
        model.insert("renamed by macOS.bin".into(), v);
        std::fs::create_dir(a.mp.join("made by macOS")).map_err(io)?;
        let body = rng.bytes(70_000);
        std::fs::write(a.mp.join("made by macOS/Ünïcode name, quite long indeed.bin"), &body).map_err(io)?;
        model.insert("made by macOS".into(), Item::Dir);
        model.insert("made by macOS/Ünïcode name, quite long indeed.bin".into(), Item::File(body));
        for junk in [".fseventsd", ".Spotlight-V100", ".Trashes", ".TemporaryItems"] {
            let _ = std::fs::remove_dir_all(a.mp.join(junk));
        }
    }
    let (mem, mut f) = mount_image(std::fs::read(&path).unwrap(), k.bs, true)?;
    let mut got = fs_tree(&mut *f).map_err(e)?;
    got.retain(|p, _| !p.split('/').any(crate::util::hidden));
    diff(&model, &got).map_err(|x| format!("after macOS edits: {x}"))?;
    let dir = resolve(&mut *f, "made by macOS").map_err(e)?;
    let ino = f.create(dir, "written by the driver.bin", false).map_err(e)?;
    let body = rng.bytes(50_000);
    f.write(ino, 0, &body).map_err(e)?;
    model.insert("made by macOS/written by the driver.bin".into(), Item::File(body));
    let root = f.root();
    f.rename(root, "renamed by macOS.bin", dir, "moved by the driver.bin").map_err(e)?;
    let v = model.remove("renamed by macOS.bin").unwrap();
    model.insert("made by macOS/moved by the driver.bin".into(), v);
    f.sync().map_err(e)?;
    drop(f);
    std::fs::write(&path, mem.data()).unwrap();
    img::fsck(&path, k.exfat).map_err(|x| format!("fsck: {x}"))?;
    compare_mac(&path, mp, &model, &BTreeMap::new(), k.exfat).map_err(|x| format!("macOS view: {x}"))?;
    let _ = std::fs::remove_file(&path);
    Ok(())
}
