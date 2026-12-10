use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;

use crate::block::{FileDev, Handle, Mem};
use crate::fs::part::{self, PartKind};
use crate::fs::{self, Error, FileSystem, Ino, S_IFLNK, S_IFMT};
use crate::parts::{BASIC, LINUX, gpt, mbr_entry};
use crate::suites::Report;
use crate::util::{Item, Rng, Tree, diff, join, read_all, resolve, scratch, sh, split, write_tree};

const SBIN: [&str; 2] = ["/opt/homebrew/opt/e2fsprogs/sbin", "/usr/local/opt/e2fsprogs/sbin"];

pub fn tool(name: &str) -> Option<String> {
    if crate::util::have(name) {
        return Some(name.into());
    }
    SBIN.iter().map(|d| format!("{d}/{name}")).find(|p| Path::new(p).exists())
}

pub fn available() -> bool {
    ["mke2fs", "e2fsck", "debugfs", "dumpe2fs"].iter().all(|t| tool(t).is_some())
}

fn run(name: &str, args: &[&str]) -> (bool, String) {
    sh(&tool(name).unwrap_or_else(|| name.into()), args)
}

fn ps(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn e(x: Error) -> String {
    format!("{x:?}")
}

pub fn mkfs(img: &Path, mb: u64, args: &[&str], src: Option<&Path>) -> Result<(), String> {
    let _ = std::fs::remove_file(img);
    std::fs::File::create(img).and_then(|f| f.set_len(mb << 20)).map_err(|x| x.to_string())?;
    let src = src.map(ps);
    let path = ps(img);
    let mut a: Vec<&str> = vec!["-F", "-q", "-L", "BRAMBLE"];
    a.extend_from_slice(args);
    if let Some(s) = &src {
        a.push("-d");
        a.push(s);
    }
    a.push(&path);
    let (ok, out) = run("mke2fs", &a);
    if ok { Ok(()) } else { Err(format!("mke2fs {args:?}: {out}")) }
}

fn field(h: &str, key: &str) -> Option<String> {
    h.lines().find_map(|l| l.strip_prefix(key).map(|v| v.trim_start_matches(':').trim().to_string()))
}

pub fn clean(img: &Path) -> Result<(), String> {
    let p = ps(img);
    let (ok, out) = run("e2fsck", &["-fn", &p]);
    if !ok || out.contains("skipping journal") {
        let lines: Vec<&str> = out.lines().filter(|l| !l.starts_with("Pass ") && !l.starts_with("e2fsck ")).take(12).collect();
        return Err(format!("e2fsck: {}", lines.join(" | ")));
    }
    let (_, h) = run("dumpe2fs", &["-h", &p]);
    if field(&h, "Filesystem features").is_some_and(|f| f.contains("needs_recovery")) {
        return Err("needs_recovery is still set".into());
    }
    if field(&h, "Journal start").is_some_and(|v| v != "0") {
        return Err("the journal is not empty".into());
    }
    if field(&h, "Filesystem state").as_deref() != Some("clean") {
        return Err(format!("state is {:?}", field(&h, "Filesystem state")));
    }
    Ok(())
}

pub fn dbg(img: &Path, cmd: &str) -> String {
    run("debugfs", &["-R", cmd, &ps(img)]).1
}

fn dbg_w(img: &Path, cmds: &[String]) -> Result<String, String> {
    let f = img.with_extension("cmds");
    std::fs::write(&f, cmds.join("\n") + "\n").map_err(|x| x.to_string())?;
    let (ok, out) = run("debugfs", &["-w", "-f", &ps(&f), &ps(img)]);
    if ok { Ok(out) } else { Err(out) }
}

fn skip_root(path: &str, name: &str) -> bool {
    path.is_empty() && name == "lost+found"
}

pub fn host(root: &Path) -> Result<Tree, String> {
    let mut t = Tree::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, path)) = stack.pop() {
        for x in std::fs::read_dir(&dir).map_err(|x| x.to_string())? {
            let x = x.map_err(|x| x.to_string())?;
            let name = x.file_name().to_string_lossy().into_owned();
            if skip_root(&path, &name) {
                continue;
            }
            let p = join(&path, &name);
            let ft = x.file_type().map_err(|x| x.to_string())?;
            if ft.is_symlink() {
                let to = std::fs::read_link(x.path()).map_err(|x| x.to_string())?;
                t.insert(p, Item::File(format!("->{}", to.to_string_lossy()).into_bytes()));
            } else if ft.is_dir() {
                t.insert(p.clone(), Item::Dir);
                stack.push((x.path(), p));
            } else {
                t.insert(p, Item::File(std::fs::read(x.path()).map_err(|x| x.to_string())?));
            }
        }
    }
    Ok(t)
}

pub fn guest(f: &mut dyn FileSystem) -> Result<Tree, String> {
    let mut t = Tree::new();
    let mut stack = vec![(f.root(), String::new())];
    while let Some((ino, path)) = stack.pop() {
        for (name, child) in f.list(ino).map_err(|x| format!("list {path:?}: {x:?}"))? {
            if skip_root(&path, &name) {
                continue;
            }
            let p = join(&path, &name);
            let m = f.meta(child).map_err(|x| format!("meta {p:?}: {x:?}"))?;
            let mode = m.posix.map_or(0, |x| x.mode);
            if m.dir {
                t.insert(p.clone(), Item::Dir);
                stack.push((child, p));
            } else if mode & S_IFMT == S_IFLNK {
                let to = f.readlink(child).map_err(|x| format!("readlink {p:?}: {x:?}"))?;
                t.insert(p, Item::File(format!("->{to}").into_bytes()));
            } else {
                let d = read_all(f, child, m.size).map_err(|x| format!("read {p:?}: {x:?}"))?;
                t.insert(p, Item::File(d));
            }
        }
    }
    Ok(t)
}

pub fn open_dev(h: Handle, rw: bool) -> Result<Box<dyn FileSystem>, String> {
    let parts = part::scan(&h);
    let p = parts.iter().find(|p| p.kind == PartKind::Ext).cloned().ok_or_else(|| format!("no ext volume found: {parts:?}"))?;
    fs::mount_any(h, p.start, p.blocks, !rw).map_err(|x| format!("mount: {x:?}"))
}

pub fn open(img: &Path, sec: usize, rw: bool) -> Result<Box<dyn FileSystem>, String> {
    open_dev(Handle::new(Box::new(FileDev::open(img, sec))), rw)
}

fn source(rng: &mut Rng, many: usize) -> Tree {
    let mut t = Tree::new();
    t.insert("small".into(), Item::Dir);
    for (i, n) in [0usize, 1, 59, 60, 61, 1023, 1024, 1025, 4095, 4096, 4097, 65536, 100_000, 1 << 20, (3 << 20) + 17].into_iter().enumerate() {
        t.insert(format!("small/s{i:02}_{n}.bin"), Item::File(rng.bytes(n)));
    }
    let mut p = String::from("deep");
    t.insert(p.clone(), Item::Dir);
    for i in 0..12 {
        p = format!("{p}/level {i:02}");
        t.insert(p.clone(), Item::Dir);
    }
    t.insert(format!("{p}/bottom.txt"), Item::File(b"bottom of the tree".to_vec()));
    t.insert("names".into(), Item::Dir);
    let long = "L".repeat(250) + ".txt";
    for n in ["Zażółć gęślą jaźń.txt", "日本語のファイル名.txt", "emoji 😀🎉.txt", "spaces  and\ttabs", "UPPER lower", long.as_str()] {
        t.insert(format!("names/{n}"), Item::File(n.as_bytes().to_vec()));
    }
    t.insert("many".into(), Item::Dir);
    for i in 0..many {
        t.insert(format!("many/entry number {i:05} with a longer name"), Item::File(format!("{i}").into_bytes()));
    }
    t.insert("empty".into(), Item::Dir);
    t
}

fn add_links(dir: &Path, t: &mut Tree) {
    let slow = "x/".repeat(70) + "target";
    for (name, to) in [("fast link", "small/s01_1.bin"), ("slow link", slow.as_str()), ("dangling", "nowhere")] {
        symlink(to, dir.join(name)).unwrap();
        t.insert(name.into(), Item::File(format!("->{to}").into_bytes()));
    }
    std::fs::hard_link(dir.join("small/s05_1023.bin"), dir.join("hard link")).unwrap();
    let d = t.get("small/s05_1023.bin").cloned().unwrap();
    t.insert("hard link".into(), d);
}

struct Variant {
    name: &'static str,
    args: &'static [&'static str],
    mb: u64,
    index: bool,
    write: bool,
    ro: bool,
}

const VARIANTS: &[Variant] = &[
    Variant { name: "ext4", args: &["-t", "ext4"], mb: 96, index: true, write: true, ro: false },
    Variant { name: "ext4-4k", args: &["-t", "ext4", "-b", "4096"], mb: 128, index: true, write: true, ro: false },
    Variant { name: "ext4-gdt-csum", args: &["-t", "ext4", "-O", "^metadata_csum,uninit_bg"], mb: 96, index: true, write: true, ro: false },
    Variant { name: "ext4-32bit", args: &["-t", "ext4", "-O", "^64bit"], mb: 96, index: false, write: true, ro: false },
    Variant { name: "ext4-no-journal", args: &["-t", "ext4", "-O", "^has_journal"], mb: 96, index: false, write: true, ro: false },
    Variant { name: "ext4-128", args: &["-t", "ext4", "-I", "128"], mb: 96, index: false, write: true, ro: false },
    Variant { name: "ext4-meta-bg", args: &["-t", "ext4", "-O", "meta_bg,^resize_inode"], mb: 96, index: false, write: true, ro: false },
    Variant { name: "ext4-inline", args: &["-t", "ext4", "-O", "inline_data"], mb: 96, index: false, write: true, ro: false },
    Variant { name: "ext3", args: &["-t", "ext3"], mb: 96, index: true, write: true, ro: false },
    Variant { name: "ext2", args: &["-t", "ext2"], mb: 96, index: false, write: true, ro: false },
    Variant { name: "ext2-4k", args: &["-t", "ext2", "-b", "4096"], mb: 128, index: false, write: true, ro: false },
    Variant { name: "bigalloc", args: &["-t", "ext4", "-O", "bigalloc", "-C", "16384"], mb: 128, index: false, write: false, ro: true },
    Variant { name: "quota", args: &["-t", "ext4", "-O", "quota"], mb: 96, index: true, write: false, ro: true },
];

fn host_owner(src: &Path) -> (u32, u32) {
    let m = std::fs::metadata(src.join("small/s01_1.bin")).unwrap();
    (m.uid(), m.gid())
}

fn check_posix(f: &mut dyn FileSystem, src: &Path) -> Result<(), String> {
    for p in ["small/s01_1.bin", "small/s09_4096.bin", "deep", "names/emoji 😀🎉.txt"] {
        let m = std::fs::symlink_metadata(src.join(p)).unwrap();
        let ino = resolve(f, p).map_err(e)?;
        let x = f.meta(ino).map_err(e)?.posix.ok_or("no posix")?;
        if x.mode != m.mode() || x.uid != m.uid() || x.gid != m.gid() {
            return Err(format!("{p}: mode {:o} uid {} gid {} vs {:o} {} {}", x.mode, x.uid, x.gid, m.mode(), m.uid(), m.gid()));
        }
        let want = m.mtime() as u64 * 1_000_000_000;
        if x.mtime_ns != want {
            return Err(format!("{p}: mtime {} vs {want}", x.mtime_ns));
        }
    }
    let a = resolve(f, "hard link").map_err(e)?;
    let b = resolve(f, "small/s05_1023.bin").map_err(e)?;
    let n = f.meta(a).map_err(e)?.posix.map_or(0, |x| x.nlink);
    if a != b || n != 2 {
        return Err(format!("hard link: inodes {a} {b}, links {n}"));
    }
    Ok(())
}

fn lookups(f: &mut dyn FileSystem, t: &Tree) -> Result<(), String> {
    for p in t.keys() {
        resolve(f, p).map_err(|x| format!("lookup {p:?}: {x:?}"))?;
    }
    let (d, _) = split("many/entry number 00007 with a longer name");
    let dir = resolve(f, d).map_err(e)?;
    match f.lookup(dir, "entry number 99999 with a longer name") {
        Err(Error::NotFound) => Ok(()),
        x => Err(format!("missing name: {x:?}")),
    }
}

pub fn suite(work: &Path, rep: &mut Report, only: Option<&str>) {
    let dir = scratch(work, "ext4");
    let mut rng = Rng(0xE474_0000_0000_0001);
    let src = dir.join("src");
    let mut tree = source(&mut rng, 600);
    write_tree(&src, &tree);
    add_links(&src, &mut tree);
    for v in VARIANTS {
        if only.is_some_and(|o| o != v.name && o != "read" && o != "write") {
            continue;
        }
        let img = dir.join(format!("{}.img", v.name));
        if let Err(x) = mkfs(&img, v.mb, v.args, Some(&src)) {
            rep.bad(&format!("{}: mkfs", v.name), &x);
            continue;
        }
        if v.index {
            let _ = run("e2fsck", &["-fyD", &ps(&img)]);
        }
        rep.check(&format!("{}: mkfs image is clean", v.name), clean(&img));
        read_variant(v, &img, &src, &tree, rep);
        if v.write && only != Some("read") {
            write_variant(v, &img, &tree, &mut rng, rep);
        }
    }
    if only.is_none() || only == Some("journal") {
        journal_suite(&dir, rep);
    }
    if only.is_none() || only == Some("part") {
        part_suite(&dir, &mut rng, rep);
    }
    if only.is_none() || only == Some("refuse") {
        refuse_suite(&dir, rep);
    }
    if only.is_none() || only == Some("kept") {
        kept_suite(&dir, rep);
    }
    if only.is_none() || only == Some("power") {
        power_suite(&dir, rep);
    }
    if only.is_none() || only == Some("fuzz") {
        fuzz_suite(&dir, rep);
    }
}

fn read_variant(v: &Variant, img: &Path, src: &Path, tree: &Tree, rep: &mut Report) {
    let name = v.name;
    let mut f = match open(img, 512, false) {
        Ok(f) => f,
        Err(x) => {
            rep.bad(&format!("{name}: mount"), &x);
            return;
        }
    };
    rep.check(&format!("{name}: kind and label"), {
        let k = f.kind();
        let want = if name.starts_with("ext2") { "ext2" } else if name.starts_with("ext3") { "ext3" } else { "ext4" };
        if k == want && f.label() == "BRAMBLE" { Ok(()) } else { Err(format!("{k} {:?}", f.label())) }
    });
    rep.check(&format!("{name}: tree matches mkfs source"), guest(f.as_mut()).and_then(|g| diff(tree, &g)));
    rep.check(&format!("{name}: lookups"), lookups(f.as_mut(), tree));
    rep.check(&format!("{name}: owners, modes, times, links"), check_posix(f.as_mut(), src));
    if v.ro {
        rep.check(&format!("{name}: mounted read-only with a reason"), match (f.read_only(), f.health()) {
            (true, Some(h)) if h.starts_with("read-only") => Ok(()),
            x => Err(format!("{x:?}")),
        });
        drop(f);
        rep.check(&format!("{name}: rw request stays read-only"), open(img, 512, true).map(|f| f.read_only()).and_then(|r| if r { Ok(()) } else { Err("writable".into()) }));
        return;
    }
    drop(f);
    let mut f = match open(img, 512, true) {
        Ok(f) => f,
        Err(x) => {
            rep.bad(&format!("{name}: mount rw"), &x);
            return;
        }
    };
    rep.check(&format!("{name}: writable"), if f.read_only() { Err(format!("{:?}", f.health())) } else { Ok(()) });
    rep.check(&format!("{name}: first aid on mkfs image"), f.first_aid().map(|_| ()));
    let (_total, free) = f.usage().unwrap_or((0, 0));
    let h = dbg(img, "stats");
    let want = field(&h, "Free blocks").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let bs = field(&h, "Block size").and_then(|v| v.parse::<u64>().ok()).unwrap_or(1);
    let reserved = field(&h, "Reserved block count").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    rep.check(&format!("{name}: free space"), if free == want.saturating_sub(reserved) * bs { Ok(()) } else { Err(format!("{free} vs {} blocks of {bs}", want - reserved)) });
    let _ = f.sync();
    drop(f);
    rep.check(&format!("{name}: clean after an idle rw mount"), clean(img));
}

fn wr(f: &mut dyn FileSystem, m: &mut Tree, path: &str, data: &[u8]) -> Result<Ino, String> {
    let (d, n) = split(path);
    let dir = resolve(f, d).map_err(|x| format!("resolve {d:?}: {x:?}"))?;
    let ino = match f.lookup(dir, n) {
        Ok(i) => {
            f.truncate(i, 0).map_err(e)?;
            i
        }
        Err(_) => f.create(dir, n, false).map_err(|x| format!("create {path:?}: {x:?}"))?,
    };
    let mut off = 0;
    while off < data.len() {
        let k = (data.len() - off).min(200_000);
        let got = f.write(ino, off as u64, &data[off..off + k]).map_err(|x| format!("write {path:?}: {x:?}"))?;
        off += got;
    }
    m.insert(path.into(), Item::File(data.to_vec()));
    Ok(ino)
}

fn mkdir(f: &mut dyn FileSystem, m: &mut Tree, path: &str) -> Result<Ino, String> {
    let (d, n) = split(path);
    let dir = resolve(f, d).map_err(e)?;
    let i = f.create(dir, n, true).map_err(|x| format!("mkdir {path:?}: {x:?}"))?;
    m.insert(path.into(), Item::Dir);
    Ok(i)
}

fn rm(f: &mut dyn FileSystem, m: &mut Tree, path: &str) -> Result<(), String> {
    let (d, n) = split(path);
    let dir = resolve(f, d).map_err(e)?;
    f.remove(dir, n).map_err(|x| format!("remove {path:?}: {x:?}"))?;
    m.remove(path);
    Ok(())
}

fn mv(f: &mut dyn FileSystem, m: &mut Tree, from: &str, to: &str) -> Result<(), String> {
    let (a, an) = split(from);
    let (b, bn) = split(to);
    let ad = resolve(f, a).map_err(e)?;
    let bd = resolve(f, b).map_err(e)?;
    f.rename(ad, an, bd, bn).map_err(|x| format!("rename {from:?} {to:?}: {x:?}"))?;
    let moved: Vec<(String, Item)> = m.iter().filter(|(k, _)| *k == from || k.starts_with(&format!("{from}/"))).map(|(k, v)| (k.clone(), v.clone())).collect();
    m.retain(|k, _| !(k == to || k.starts_with(&format!("{to}/"))));
    for (k, v) in moved {
        m.remove(&k);
        m.insert(format!("{to}{}", &k[from.len()..]), v);
    }
    Ok(())
}

fn patch(f: &mut dyn FileSystem, m: &mut Tree, path: &str, off: u64, data: &[u8]) -> Result<(), String> {
    let ino = resolve(f, path).map_err(e)?;
    let n = f.write(ino, off, data).map_err(|x| format!("write {path:?}: {x:?}"))?;
    if n != data.len() {
        return Err(format!("short write {n}"));
    }
    if let Some(Item::File(v)) = m.get_mut(path) {
        let end = off as usize + data.len();
        if v.len() < end {
            v.resize(end, 0);
        }
        v[off as usize..end].copy_from_slice(data);
    }
    Ok(())
}

fn cut(f: &mut dyn FileSystem, m: &mut Tree, path: &str, size: u64) -> Result<(), String> {
    let ino = resolve(f, path).map_err(e)?;
    f.truncate(ino, size).map_err(|x| format!("truncate {path:?}: {x:?}"))?;
    if let Some(Item::File(v)) = m.get_mut(path) {
        v.resize(size as usize, 0);
    }
    Ok(())
}

fn ln_s(f: &mut dyn FileSystem, m: &mut Tree, path: &str, to: &str) -> Result<(), String> {
    let (d, n) = split(path);
    let dir = resolve(f, d).map_err(e)?;
    f.symlink(dir, n, to, 0, 0).map_err(|x| format!("symlink {path:?}: {x:?}"))?;
    m.insert(path.into(), Item::File(format!("->{to}").into_bytes()));
    Ok(())
}

fn ln(f: &mut dyn FileSystem, m: &mut Tree, from: &str, to: &str) -> Result<(), String> {
    let ino = resolve(f, from).map_err(e)?;
    let (d, n) = split(to);
    let dir = resolve(f, d).map_err(e)?;
    f.link(ino, dir, n).map_err(|x| format!("link {from:?} {to:?}: {x:?}"))?;
    let v = m.get(from).cloned().ok_or("no source")?;
    m.insert(to.into(), v);
    Ok(())
}

fn scenario(f: &mut dyn FileSystem, m: &mut Tree, rng: &mut Rng, bs: usize, inline: bool) -> Result<(), String> {
    mkdir(f, m, "w")?;
    mkdir(f, m, "w/sub")?;
    mkdir(f, m, "w/sub/deeper")?;
    for (i, n) in [0, 1, 100, bs - 1, bs, bs + 1, 3 * bs + 5, 70_000].into_iter().enumerate() {
        wr(f, m, &format!("w/s{i}"), &rng.bytes(n))?;
    }
    f.sync().map_err(e)?;
    mkdir(f, m, "frag")?;
    for i in 0..300 {
        wr(f, m, &format!("frag/f{i:03}"), &rng.bytes(bs))?;
    }
    for i in (0..300).step_by(2) {
        rm(f, m, &format!("frag/f{i:03}"))?;
    }
    wr(f, m, "w/big.bin", &rng.bytes(5 << 20 | 123))?;
    let a = wr(f, m, "w/many_a.bin", &[])?;
    let b = wr(f, m, "w/many_b.bin", &[])?;
    let (mut da, mut db) = (Vec::new(), Vec::new());
    for k in 0..400 {
        let x = rng.bytes(bs);
        let y = rng.bytes(bs);
        f.write(a, (k * bs) as u64, &x).map_err(e)?;
        f.write(b, (k * bs) as u64, &y).map_err(e)?;
        da.extend_from_slice(&x);
        db.extend_from_slice(&y);
    }
    m.insert("w/many_a.bin".into(), Item::File(da));
    m.insert("w/many_b.bin".into(), Item::File(db));
    f.sync().map_err(e)?;
    patch(f, m, "w/s6", bs as u64 - 500, &rng.bytes(1000))?;
    patch(f, m, "w/s1", 5 * bs as u64 + 3, b"past the end")?;
    patch(f, m, "w/big.bin", 1 << 20, &rng.bytes(3 * bs + 7))?;
    wr(f, m, "w/sparse.bin", &[])?;
    patch(f, m, "w/sparse.bin", 7 << 20, b"far away")?;
    patch(f, m, "w/sparse.bin", 0, b"start")?;
    cut(f, m, "w/s7", 5000)?;
    cut(f, m, "w/s2", 9000)?;
    cut(f, m, "w/many_a.bin", (123 * bs + 17) as u64)?;
    cut(f, m, "w/big.bin", (3 << 20) + 5)?;
    f.sync().map_err(e)?;
    mv(f, m, "w/s2", "w/s2 renamed")?;
    mv(f, m, "w/s3", "w/sub/s3")?;
    mv(f, m, "w/s4", "w/s5")?;
    wr(f, m, "w/sub/deeper/inside", b"inside")?;
    mv(f, m, "w/sub/deeper", "frag/deeper")?;
    mkdir(f, m, "w/emptyd")?;
    mv(f, m, "frag/deeper", "w/emptyd")?;
    wr(f, m, "w/emptyd/second", b"second")?;
    rm(f, m, "w/s0")?;
    mkdir(f, m, "w/gone")?;
    rm(f, m, "w/gone")?;
    ln(f, m, "w/s1", "w/sub/s1 link")?;
    ln(f, m, "w/s1", "hl")?;
    rm(f, m, "w/s1")?;
    ln_s(f, m, "w/fast", "s5")?;
    ln_s(f, m, "w/slow", &"long/".repeat(24))?;
    ln_s(f, m, "w/slower", &"y".repeat(900.min(bs - 1)))?;
    f.sync().map_err(e)?;
    mkdir(f, m, "w/big dir")?;
    for i in 0..1500 {
        wr(f, m, &format!("w/big dir/file-{i:04}-{}", "n".repeat(i % 40)), format!("{i}").as_bytes())?;
    }
    for i in (0..1500).step_by(3) {
        rm(f, m, &format!("w/big dir/file-{i:04}-{}", "n".repeat(i % 40)))?;
    }
    mv(f, m, "w/big dir/file-0001-n", "w/big dir/renamed one")?;
    f.sync().map_err(e)?;
    if !inline {
        for i in (0..600).step_by(5) {
            rm(f, m, &format!("many/entry number {i:05} with a longer name"))?;
        }
        mv(f, m, "many/entry number 00001 with a longer name", "many/first")?;
        for i in 0..80 {
            wr(f, m, &format!("many/added {i}"), b"added")?;
        }
        rm(f, m, "small/s14_3145745.bin")?;
        mv(f, m, "names/日本語のファイル名.txt", "deep/moved.txt")?;
        cut(f, m, "small/s13_1048576.bin", 4321)?;
        patch(f, m, "small/s12_100000.bin", 99_000, &rng.bytes(5000))?;
        rm(f, m, "dangling")?;
        mv(f, m, "deep/level 00", "empty/level 00")?;
    }
    let ino = resolve(f, "w/s5").map_err(e)?;
    f.set_mode(ino, 0o600).map_err(e)?;
    f.set_owner(ino, 1234, 4321).map_err(e)?;
    f.set_mtime(ino, 1_700_000_000).map_err(e)?;
    let root = f.root();
    let sub = resolve(f, "w/sub").map_err(e)?;
    match f.remove(root, "w") {
        Err(Error::NotEmpty) => {}
        x => return Err(format!("removing a full folder: {x:?}")),
    }
    match f.rename(root, "w", sub, "loop") {
        Err(_) => {}
        Ok(()) => return Err("moved a folder into itself".into()),
    }
    f.sync().map_err(e)
}

fn stat_has(img: &Path, path: &str, want: &[&str]) -> Result<(), String> {
    let s = dbg(img, &format!("stat \"/{path}\""));
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    for w in want {
        if !flat.contains(w) {
            return Err(format!("{path}: no {w:?} in {}", flat.chars().take(300).collect::<String>()));
        }
    }
    Ok(())
}

fn write_variant(v: &Variant, img: &Path, base: &Tree, rng: &mut Rng, rep: &mut Report) {
    let name = v.name;
    let mut m = base.clone();
    let inline = name.contains("inline");
    let bs = if name.ends_with("4k") { 4096 } else { 1024 };
    let mut f = match open(img, 512, true) {
        Ok(f) => f,
        Err(x) => {
            rep.bad(&format!("{name}: mount rw"), &x);
            return;
        }
    };
    let r = scenario(f.as_mut(), &mut m, rng, bs, inline);
    rep.check(&format!("{name}: write scenario"), r);
    rep.check(&format!("{name}: first aid after writes"), f.first_aid().map(|_| ()));
    rep.check(&format!("{name}: tree before remount"), guest(f.as_mut()).and_then(|g| diff(&m, &g)));
    drop(f);
    rep.check(&format!("{name}: e2fsck -fn clean after writes"), clean(img));
    rep.check(&format!("{name}: tree after remount"), open(img, 512, false).and_then(|mut f| guest(f.as_mut())).and_then(|g| diff(&m, &g)));
    let out = img.with_extension("dump");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).unwrap();
    let _ = dbg(img, &format!("rdump / \"{}\"", ps(&out)));
    let root = out.join(img.file_stem().map(|_| "").unwrap_or(""));
    let small = |t: &mut Tree| t.retain(|k, v| !inline || !matches!(m.get(k), Some(Item::File(d)) if d.len() < 200) || matches!(v, Item::Dir));
    let mut want = m.clone();
    small(&mut want);
    rep.check(&format!("{name}: debugfs sees the changes"), host(&root).and_then(|mut t| {
        small(&mut t);
        diff(&want, &t)
    }));
    rep.check(&format!("{name}: debugfs stat"), stat_has(img, "w/s5", &["Mode: 0600", "User: 1234 Group: 4321"]).and_then(|_| stat_has(img, "hl", &["Links: 2"])).and_then(|_| {
        let s = dbg(img, "stat /w/s5");
        if s.contains("mtime: 0x6553f100") { Ok(()) } else { Err(s.lines().filter(|l| l.contains("time")).collect::<Vec<_>>().join(" | ")) }
    }));
    if !name.starts_with("ext2") && !name.starts_with("ext3") && !name.contains("32bit") {
        let x = dbg(img, "ex /w/many_b.bin");
        let n = x.lines().filter(|l| l.trim_start().starts_with(|c: char| c.is_ascii_digit())).count();
        rep.check(&format!("{name}: many extents"), if n > 100 { Ok(()) } else { Err(format!("{n} extent lines")) });
    }
    let _ = std::fs::remove_dir_all(&out);
}

fn journal_suite(dir: &Path, rep: &mut Report) {
    let src = dir.join("jsrc");
    let _ = std::fs::remove_dir_all(&src);
    std::fs::create_dir_all(&src).unwrap();
    let a = vec![b'a'; 4096];
    let b = vec![b'b'; 4096];
    std::fs::write(src.join("a.txt"), &a).unwrap();
    std::fs::write(src.join("b.txt"), &b).unwrap();
    std::fs::write(src.join("c.txt"), b"unchanged").unwrap();
    let img = dir.join("journal.img");
    let blocks = |img: &Path| -> Option<(u64, u64)> {
        let pa = dbg(img, "bmap /a.txt 0").lines().filter_map(|l| l.trim().parse::<u64>().ok()).next()?;
        let pb = dbg(img, "bmap /b.txt 0").lines().filter_map(|l| l.trim().parse::<u64>().ok()).next()?;
        Some((pa, pb))
    };
    let fresh = vec![b'N'; 4096];
    let data = dir.join("jdata.bin");
    std::fs::write(&data, [fresh.clone(), fresh.clone()].concat()).unwrap();
    for (label, csum) in [("csum v3", true), ("no csum", false)] {
        if let Err(x) = mkfs(&img, 64, &["-t", "ext4", "-b", "4096"], Some(&src)) {
            rep.bad("journal: mkfs", &x);
            return;
        }
        let Some((pa, pb)) = blocks(&img) else {
            rep.bad("journal: bmap", "no blocks");
            return;
        };
        let jo = if csum { "jo -c" } else { "jo" };
        let cmds = vec![jo.to_string(), format!("jw -b {pa},{pb} {}", ps(&data)), format!("jw -r {pb}"), "jc".into()];
        if let Err(x) = dbg_w(&img, &cmds) {
            rep.bad(&format!("journal {label}: debugfs"), &x);
            continue;
        }
        let h = run("dumpe2fs", &["-h", &ps(&img)]).1;
        if !field(&h, "Filesystem features").is_some_and(|f| f.contains("needs_recovery")) {
            rep.bad(&format!("journal {label}: dirty image"), "debugfs did not leave needs_recovery");
            continue;
        }
        let before = std::fs::read(&img).unwrap();
        let want = |f: &mut dyn FileSystem| -> Result<(), String> {
            let get = |f: &mut dyn FileSystem, p: &str, n: u64| -> Result<Vec<u8>, String> {
                let i = resolve(f, p).map_err(e)?;
                read_all(f, i, n).map_err(e)
            };
            let ga = get(f, "a.txt", 4096)?;
            let gb = get(f, "b.txt", 4096)?;
            let gc = get(f, "c.txt", 9)?;
            if ga != fresh {
                return Err("a.txt was not replayed".into());
            }
            if gb != b {
                return Err("b.txt was replayed despite its revoke".into());
            }
            if gc != b"unchanged" {
                return Err("c.txt changed".into());
            }
            Ok(())
        };
        rep.check(&format!("journal {label}: read-only mount sees the replay"), open(&img, 512, false).and_then(|mut f| want(f.as_mut())));
        rep.check(&format!("journal {label}: read-only mount leaves the disk alone"), if std::fs::read(&img).unwrap() == before { Ok(()) } else { Err("image changed".into()) });
        rep.check(&format!("journal {label}: rw mount replays"), open(&img, 512, true).and_then(|mut f| {
            want(f.as_mut())?;
            wr(f.as_mut(), &mut Tree::new(), "after.txt", b"written after replay")?;
            f.sync().map_err(e)
        }));
        rep.check(&format!("journal {label}: clean after replay"), clean(&img));
        rep.check(&format!("journal {label}: replay persisted"), open(&img, 512, false).and_then(|mut f| want(f.as_mut())));
    }
    let img2 = dir.join("journal-own.img");
    if mkfs(&img2, 64, &["-t", "ext4"], None).is_ok() {
        let r = open(&img2, 512, true).and_then(|mut f| {
            let mut m = Tree::new();
            for i in 0..50 {
                wr(f.as_mut(), &mut m, &format!("j{i}"), &vec![i as u8; 3000])?;
            }
            f.sync().map_err(e)?;
            wr(f.as_mut(), &mut m, "late", b"late")?;
            Ok(())
        });
        rep.check("journal: unsynced writes are committed at unmount", r.and_then(|_| clean(&img2)).and_then(|_| {
            let mut f = open(&img2, 512, false)?;
            let i = resolve(f.as_mut(), "late").map_err(e)?;
            if read_all(f.as_mut(), i, 4).map_err(e)? == b"late" { Ok(()) } else { Err("late file lost".into()) }
        }));
    }
}

fn part_suite(dir: &Path, rng: &mut Rng, rep: &mut Report) {
    let fsimg = dir.join("part-fs.img");
    if let Err(x) = mkfs(&fsimg, 32, &["-t", "ext4"], None) {
        rep.bad("part: mkfs", &x);
        return;
    }
    let inner = std::fs::read(&fsimg).unwrap();
    let n = (inner.len() / 512) as u64;
    for (label, kind) in [("mbr 0x83", 0u8), ("gpt linux", 1), ("gpt basic data", 2)] {
        let total = 2048 + n + 2048;
        let mut d = match kind {
            0 => {
                let mut d = vec![0u8; total as usize * 512];
                mbr_entry(&mut d, 0, 0, 0x0C, 1, 2000);
                mbr_entry(&mut d, 0, 1, 0x83, 2048, n as u32);
                d
            }
            1 => gpt(512, total, &[(LINUX, 2048, 2048 + n - 1, "root")]),
            _ => gpt(512, total, &[(BASIC, 2048, 2048 + n - 1, "data")]),
        };
        d[2048 * 512..(2048 + n as usize) * 512].copy_from_slice(&inner);
        let mem = Mem::new(d, 512);
        let parts = part::scan(&mem.handle());
        rep.check(&format!("part {label}: detected as ext"), if parts.iter().any(|p| p.kind == PartKind::Ext && p.start == 2048) { Ok(()) } else { Err(format!("{parts:?}")) });
        let data = rng.bytes(200_000);
        let r = open_dev(mem.handle(), true).and_then(|mut f| {
            wr(f.as_mut(), &mut Tree::new(), "on a partition", &data)?;
            f.sync().map_err(e)
        });
        rep.check(&format!("part {label}: write"), r);
        let out = dir.join("part-out.img");
        std::fs::write(&out, &mem.data()[2048 * 512..(2048 + n as usize) * 512]).unwrap();
        rep.check(&format!("part {label}: clean"), clean(&out));
        let tmp = dir.join("part-dump.bin");
        let _ = std::fs::remove_file(&tmp);
        dbg(&out, &format!("dump \"/on a partition\" {}", ps(&tmp)));
        rep.check(&format!("part {label}: debugfs reads the file"), if std::fs::read(&tmp).ok().as_deref() == Some(&data[..]) { Ok(()) } else { Err("content differs".into()) });
    }
    let img = dir.join("sector4k.img");
    if mkfs(&img, 64, &["-t", "ext4", "-b", "4096"], None).is_ok() {
        let r = open(&img, 4096, true).and_then(|mut f| {
            wr(f.as_mut(), &mut Tree::new(), "four k", &vec![7u8; 50_000])?;
            f.sync().map_err(e)
        });
        rep.check("4096-byte sectors: write", r.and_then(|_| clean(&img)));
    }
}

fn refuse_suite(dir: &Path, rep: &mut Report) {
    let img = dir.join("refuse.img");
    let cases: &[(&str, &[&str], &[&str])] = &[
        ("not cleanly unmounted", &["-t", "ext4"], &["ssv state 0"]),
        ("errors recorded", &["-t", "ext4"], &["ssv state 3"]),
        ("unknown incompat feature", &["-t", "ext4"], &["feature encrypt"]),
        ("casefold", &["-t", "ext4", "-O", "casefold"], &[]),
    ];
    for (label, args, cmds) in cases {
        if let Err(x) = mkfs(&img, 32, args, None) {
            rep.bad(&format!("refuse {label}: mkfs"), &x);
            continue;
        }
        if !cmds.is_empty() && dbg_w(&img, &cmds.iter().map(|s| s.to_string()).collect::<Vec<_>>()).is_err() {
            rep.bad(&format!("refuse {label}: debugfs"), "failed");
            continue;
        }
        let before = std::fs::read(&img).unwrap();
        let r = open(&img, 512, true).and_then(|mut f| {
            if !f.read_only() {
                return Err("mounted writable".into());
            }
            let h = f.health().unwrap_or_default();
            if !h.starts_with("read-only") {
                return Err(format!("health {h:?}"));
            }
            guest(f.as_mut()).map(|_| ())?;
            match f.create(f.root(), "nope", false) {
                Err(Error::ReadOnly) => Ok(()),
                x => Err(format!("create: {x:?}")),
            }
        });
        rep.check(&format!("refuse {label}: read-only with a reason"), r);
        rep.check(&format!("refuse {label}: disk untouched"), if std::fs::read(&img).unwrap() == before { Ok(()) } else { Err("image changed".into()) });
    }
    let r = mkfs(&img, 32, &["-t", "ext4"], None).and_then(|_| {
        let p = dbg(&img, "bmap /lost+found 0").lines().filter_map(|l| l.trim().parse::<u64>().ok()).next().ok_or("bmap")?;
        dbg_w(&img, &[format!("freeb {p}")])?;
        let mut f = open(&img, 512, true)?;
        match f.first_aid() {
            Err(x) if x.contains("marked free") => Ok(()),
            x => Err(format!("{x:?}")),
        }
    });
    rep.check("first aid finds a block marked free", r);
}

fn kept_suite(dir: &Path, rep: &mut Report) {
    let img = dir.join("kept.img");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 4096) as u8).collect();
    let put = |f: &mut dyn FileSystem, ino: Ino, at: u64, d: &[u8]| -> Result<(), String> {
        let mut off = 0;
        while off < d.len() {
            off += f.write(ino, at + off as u64, &d[off..]).map_err(e)?;
        }
        Ok(())
    };
    let r = mkfs(&img, 32, &["-t", "ext4", "-b", "4096"], None).and_then(|_| {
        let mut f = open(&img, 512, true)?;
        let root = f.root();
        let free = f.usage().map_err(e)?.1;
        let a = f.create(root, "a", false).map_err(e)?;
        let b = f.create(root, "b", false).map_err(e)?;
        put(f.as_mut(), a, 0, &data)?;
        put(f.as_mut(), b, 0, &data)?;
        f.sync().map_err(e)?;
        for name in ["a", "b"] {
            if !f.unlink_kept(root, name).map_err(e)? {
                return Err(format!("{name} still had a link after its only name went"));
            }
        }
        put(f.as_mut(), a, data.len() as u64, b"tail")?;
        f.truncate(b, 100_000).map_err(e)?;
        f.sync().map_err(e)?;
        let mut back = vec![0u8; data.len() + 4];
        let mut got = 0;
        while got < back.len() {
            let n = f.read(a, got as u64, &mut back[got..]).map_err(e)?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got != back.len() || back[..data.len()] != data[..] || &back[data.len()..] != b"tail" {
            return Err("the unlinked file lost its contents".into());
        }
        if f.lookup(root, "a").is_ok() || f.lookup(root, "b").is_ok() {
            return Err("an unlinked name can still be found".into());
        }
        f.first_aid()?;
        f.drop_kept(a).map_err(e)?;
        f.sync().map_err(e)?;
        drop(f);
        let mut f = open(&img, 512, true)?;
        f.sync().map_err(e)?;
        let left = f.usage().map_err(e)?.1;
        drop(f);
        clean(&img)?;
        if left < free {
            return Err(format!("{} bytes did not come back", free - left));
        }
        Ok(())
    });
    rep.check("unlinked open files keep their data, go on close and after a cut, e2fsck clean", r);
}

fn power_suite(dir: &Path, rep: &mut Report) {
    for (label, args, sec, torn) in [("4k blocks, torn 4k sectors", &["-t", "ext4", "-b", "4096"][..], 4096, true), ("1k blocks, 512-byte sectors", &["-t", "ext4", "-b", "1024"][..], 512, false), ("ext3", &["-t", "ext3", "-b", "4096"][..], 4096, true)] {
        power_one(dir, rep, label, args, sec, torn);
    }
}

fn power_one(dir: &Path, rep: &mut Report, label: &str, args: &[&str], sec: usize, torn: bool) {
    let base_img = dir.join("power.img");
    if let Err(x) = mkfs(&base_img, 32, args, None) {
        rep.bad("power: mkfs", &x);
        return;
    }
    let base = std::fs::read(&base_img).unwrap();
    let ops = |f: &mut dyn FileSystem, m: &mut Tree, states: &mut Vec<Tree>, rng: &mut Rng| -> Result<(), String> {
        let step = |f: &mut dyn FileSystem, m: &Tree, states: &mut Vec<Tree>| -> Result<(), String> {
            f.sync().map_err(e)?;
            states.push(m.clone());
            Ok(())
        };
        mkdir(f, m, "d")?;
        step(f, m, states)?;
        for i in 0..6 {
            wr(f, m, &format!("d/f{i}"), &rng.bytes(1000 + i * 3000))?;
            step(f, m, states)?;
        }
        mv(f, m, "d/f1", "moved")?;
        step(f, m, states)?;
        rm(f, m, "d/f2")?;
        step(f, m, states)?;
        mkdir(f, m, "d/e")?;
        step(f, m, states)?;
        mv(f, m, "d/f3", "d/e/f3")?;
        step(f, m, states)?;
        ln(f, m, "d/f4", "d/e/f4 again")?;
        step(f, m, states)?;
        ln_s(f, m, "d/e/sym", &"s".repeat(100))?;
        step(f, m, states)?;
        wr(f, m, "big", &rng.bytes(600_000))?;
        step(f, m, states)?;
        rm(f, m, "d/f0")?;
        step(f, m, states)
    };
    let mem = Mem::new(base.clone(), sec);
    let mut states = vec![Tree::new()];
    let total = match open_dev(mem.handle(), true) {
        Ok(mut f) => {
            let mut m = Tree::new();
            let r = ops(f.as_mut(), &mut m, &mut states, &mut Rng(7));
            drop(f);
            if let Err(x) = r {
                rep.bad("power: reference run", &x);
                return;
            }
            mem.0.lock().unwrap().writes
        }
        Err(x) => {
            rep.bad("power: mount", &x);
            return;
        }
    };
    let mut bad = 0;
    let mut first = String::new();
    let mut tried = 0;
    let mut e2_replayed = 0;
    let out = dir.join("power-cut.img");
    let mut cut_at = 1;
    while cut_at < total {
        tried += 1;
        let mem = Mem::new(base.clone(), sec);
        mem.0.lock().unwrap().budget = Some(cut_at);
        mem.0.lock().unwrap().torn = if torn { cut_at } else { 0 };
        if let Ok(mut f) = open_dev(mem.handle(), true) {
            let mut m = Tree::new();
            let mut st = vec![Tree::new()];
            let _ = ops(f.as_mut(), &mut m, &mut st, &mut Rng(7));
            drop(f);
        }
        let cutimg = mem.data();
        let verdict = (|| -> Result<(), String> {
            if e2_replayed < 6 {
                std::fs::write(&out, &cutimg).unwrap();
                let h = run("dumpe2fs", &["-h", &ps(&out)]).1;
                if field(&h, "Filesystem features").is_some_and(|f| f.contains("needs_recovery")) {
                    e2_replayed += 1;
                    let _ = run("e2fsck", &["-fy", &ps(&out)]);
                    clean(&out).map_err(|x| format!("after e2fsck replay of our journal: {x}"))?;
                    let g = open(&out, sec, false).and_then(|mut f| guest(f.as_mut()))?;
                    if !states.contains(&g) {
                        return Err("e2fsck replay gave a state no step produced".into());
                    }
                }
            }
            let fresh = Mem::new(cutimg.clone(), sec);
            let mut f = open_dev(fresh.handle(), true)?;
            let g = guest(f.as_mut())?;
            f.sync().map_err(e)?;
            drop(f);
            std::fs::write(&out, fresh.data()).unwrap();
            clean(&out)?;
            if !states.contains(&g) {
                return Err(format!("tree after recovery matches no step ({} entries)", g.len()));
            }
            Ok(())
        })();
        if let Err(x) = verdict {
            bad += 1;
            if first.is_empty() {
                first = format!("cut at write {cut_at}: {x}");
            }
        }
        cut_at += 1 + total / 120;
    }
    rep.check(&format!("power {label}: {tried} cuts recover to a step and e2fsck is clean ({e2_replayed} replayed by e2fsck)"), if bad == 0 { Ok(()) } else { Err(format!("{bad} bad; {first}")) });
}

fn bounded_walk(f: &mut dyn FileSystem) -> usize {
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = vec![f.root()];
    let mut n = 0;
    while let Some(d) = stack.pop() {
        if !seen.insert(d) || n > 5000 {
            continue;
        }
        let Ok(list) = f.list(d) else { continue };
        for (_, c) in list {
            n += 1;
            let Ok(m) = f.meta(c) else { continue };
            if m.dir {
                stack.push(c);
            } else if m.posix.is_some_and(|p| p.mode & S_IFMT == S_IFLNK) {
                let _ = f.readlink(c);
            } else {
                let mut buf = vec![0u8; 65536];
                let _ = f.read(c, 0, &mut buf);
                let _ = f.read(c, m.size.saturating_sub(100), &mut buf[..100]);
            }
        }
    }
    n
}

fn poke(f: &mut dyn FileSystem, rng: &mut Rng) {
    let root = f.root();
    let Ok(list) = f.list(root) else { return };
    if let Ok(i) = f.create(root, "fuzz new", false) {
        let _ = f.write(i, 0, &rng.bytes(5000));
        let _ = f.write(i, 70_000, b"far");
        let _ = f.truncate(i, 100);
    }
    let _ = f.create(root, "fuzz dir", true);
    for (name, c) in list.into_iter().take(6) {
        match rng.below(5) {
            0 => {
                let _ = f.remove(root, &name);
            }
            1 => {
                let _ = f.rename(root, &name, root, "fuzz renamed");
            }
            2 => {
                let _ = f.write(c, rng.below(10_000), &rng.bytes(3000));
            }
            3 => {
                let _ = f.truncate(c, rng.below(5000));
            }
            _ => {
                let _ = f.link(c, root, "fuzz link");
            }
        }
    }
    let _ = f.sync();
    let _ = f.first_aid();
}

fn fuzz_suite(dir: &Path, rep: &mut Report) {
    let src = dir.join("fuzz-src");
    let _ = std::fs::remove_dir_all(&src);
    let mut rng = Rng(0xF022_0000_0000_0007);
    let mut t = Tree::new();
    for i in 0..120 {
        t.insert(format!("wide/e{i:03}"), Item::File(format!("{i}").into_bytes()));
    }
    t.insert("big.bin".into(), Item::File(rng.bytes(300_000)));
    t.insert("a/b/c/d.txt".into(), Item::File(b"deep".to_vec()));
    t.insert("tiny".into(), Item::File(b"t".to_vec()));
    write_tree(&src, &t);
    symlink("x/".repeat(50), src.join("slow")).unwrap();
    symlink("tiny", src.join("fast")).unwrap();
    let iters: u64 = std::env::var("EXT4_FUZZ").ok().and_then(|v| v.parse().ok()).unwrap_or(400);
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    crate::note::QUIET.store(true, std::sync::atomic::Ordering::Relaxed);
    let data = dir.join("fuzz-journal.bin");
    std::fs::write(&data, rng.bytes(3072)).unwrap();
    for (label, args) in [("ext4", &["-t", "ext4", "-b", "1024"][..]), ("ext4 no csum", &["-t", "ext4", "-b", "1024", "-O", "^metadata_csum"][..]), ("ext2", &["-t", "ext2", "-b", "1024"][..]), ("dirty journal", &["-t", "ext4", "-b", "1024"][..])] {
        let img = dir.join("fuzz.img");
        if let Err(x) = mkfs(&img, 4, args, Some(&src)) {
            rep.bad(&format!("fuzz {label}: mkfs"), &x);
            continue;
        }
        let _ = run("e2fsck", &["-fyD", &ps(&img)]);
        let mut range = 0..600 << 10;
        if label == "dirty journal" {
            let num = |cmd: &str| dbg(&img, cmd).split_whitespace().filter_map(|w| w.parse::<usize>().ok()).next();
            let (Some(j), Some(t), Some(b)) = (num("bmap <8> 0"), num("bmap /tiny 0"), num("bmap /big.bin 5")) else {
                rep.bad("fuzz dirty journal: bmap", "no blocks");
                continue;
            };
            if let Err(x) = dbg_w(&img, &["jo -c".into(), format!("jw -b {t},{b},{} {}", b + 1, ps(&data)), format!("jw -r {b}"), "jc".into()]) {
                rep.bad("fuzz dirty journal: debugfs", &x);
                continue;
            }
            range = j * 1024..(j + 8) * 1024;
        }
        let base = std::fs::read(&img).unwrap();
        let hot: Vec<usize> = range.filter(|&i| i < base.len() && base[i] != 0).collect();
        let mut panics = Vec::new();
        let mounted = std::sync::atomic::AtomicU64::new(0);
        for it in 0..iters {
            let mut d = base.clone();
            for _ in 0..1 + rng.below(12) {
                let at = hot[rng.below(hot.len() as u64) as usize];
                d[at] = match rng.below(4) {
                    0 => 0,
                    1 => 0xFF,
                    2 => d[at] ^ (1 << rng.below(8)),
                    _ => rng.below(256) as u8,
                };
            }
            let seed = rng.next();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut r2 = Rng(seed);
                let mem = Mem::new(d, 512);
                if let Ok(mut f) = open_dev(mem.handle(), true) {
                    if bounded_walk(f.as_mut()) > 100 {
                        mounted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    poke(f.as_mut(), &mut r2);
                    bounded_walk(f.as_mut());
                }
            }));
            if r.is_err() && panics.len() < 3 {
                panics.push(it);
            }
        }
        let mounted = mounted.load(std::sync::atomic::Ordering::Relaxed);
        rep.check(&format!("fuzz {label}: {iters} corrupted images ({mounted} mostly readable) mount, read and write without a panic"), if panics.is_empty() { Ok(()) } else { Err(format!("panics at iterations {panics:?}")) });
    }
    crate::note::QUIET.store(false, std::sync::atomic::Ordering::Relaxed);
    std::panic::set_hook(prev);
}
