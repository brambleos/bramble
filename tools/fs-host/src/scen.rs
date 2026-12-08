use crate::ctx::{Ctx, R, ok, want};
use crate::fs::Error;
use crate::util::{Item, split};

pub type Scenario = fn(&mut Ctx) -> R;

pub const ALL: &[(&str, Scenario)] = &[
    ("create-small", create_small),
    ("big-write", big_write),
    ("append", append),
    ("overwrite", overwrite),
    ("truncate", truncate),
    ("sparse", sparse),
    ("rename", rename),
    ("move", moves),
    ("remove", remove),
    ("deep", deep),
    ("many", many),
    ("names", names),
    ("tails", tails),
    ("fill", fill),
    ("root-full", root_full),
    ("mtime", mtime),
    ("errors", errors),
    ("rmdir-tree", rmdir_tree),
    ("dir-grow", dir_grow),
    ("random-1", random1),
    ("random-2", random2),
    ("random-3", random3),
];

fn create_small(c: &mut Ctx) -> R {
    c.mkdir("small")?;
    let cs = cluster(c);
    for (i, n) in [0, 1, 2, 31, 511, 512, 513, 1000, 4095, 4096, 4097, cs - 1, cs, cs + 1, 3 * cs + 7, 100_000].into_iter().enumerate() {
        let d = c.rng.bytes(n);
        c.put(&format!("small/f{i:02}-{n}.bin"), &d, 1 << 20)?;
    }
    c.put("root file.txt", b"hello from bramble\n", 4096)?;
    Ok(())
}

fn cluster(c: &mut Ctx) -> usize {
    let (t, _) = c.fs.usage().unwrap();
    let cs = [512, 1024, 2048, 4096, 8192, 16384, 32768, 65536].into_iter().rev().find(|cs| t % cs == 0).unwrap_or(512);
    cs as usize
}

fn budget(c: &mut Ctx, cap: usize) -> usize {
    ((c.free() / 4) as usize).min(cap)
}

fn big_write(c: &mut Ctx) -> R {
    let n = budget(c, 6 << 20);
    let d = c.rng.bytes(n);
    c.put("big1.bin", &d, 64 << 10)?;
    let n = budget(c, 3 << 20);
    let d = c.rng.bytes(n);
    c.put("big2.bin", &d, usize::MAX)?;
    c.check("big1.bin")?;
    c.check("big2.bin")
}

fn append(c: &mut Ctx) -> R {
    c.create("log.txt")?;
    let mut size = 0u64;
    for _ in 0..400 {
        let n = 1 + c.rng.below(3000) as usize;
        let d = c.rng.bytes(n);
        c.write("log.txt", size, &d)?;
        size += n as u64;
    }
    c.check("log.txt")
}

fn overwrite(c: &mut Ctx) -> R {
    let files: Vec<String> = c.files().into_iter().filter(|f| matches!(c.model.get(f), Some(Item::File(v)) if !v.is_empty())).collect();
    for _ in 0..60 {
        let f = c.rng.pick(&files).clone();
        let Some(Item::File(v)) = c.model.get(&f) else { continue };
        let len = v.len() as u64;
        let off = c.rng.below(len);
        let n = 1 + c.rng.below((len - off).min(70_000)) as usize;
        let d = c.rng.bytes(n);
        c.write(&f, off, &d)?;
    }
    for f in files {
        c.check(&f)?;
    }
    Ok(())
}

fn truncate(c: &mut Ctx) -> R {
    let d = c.rng.bytes(100_000);
    c.put("t.bin", &d, 1 << 20)?;
    c.trunc("t.bin", 5000)?;
    c.check("t.bin")?;
    c.trunc("t.bin", 0)?;
    c.check("t.bin")?;
    c.trunc("t.bin", 70_000)?;
    c.check("t.bin")?;
    let d = c.rng.bytes(9000);
    c.write("t.bin", 30_000, &d)?;
    c.trunc("t.bin", 31_000)?;
    c.trunc("t.bin", 200_000)?;
    c.check("t.bin")?;
    let mut files = c.files();
    files.retain(|f| f != "t.bin");
    for f in files.iter().take(4) {
        let Some(Item::File(v)) = c.model.get(f) else { continue };
        let half = v.len() as u64 / 2;
        c.trunc(f, half)?;
        c.check(f)?;
    }
    let before = c.free();
    c.trunc("t.bin", 0)?;
    if c.free() <= before {
        return Err("truncate did not free clusters".into());
    }
    Ok(())
}

fn sparse(c: &mut Ctx) -> R {
    c.create("sparse.bin")?;
    c.write("sparse.bin", 1 << 20, b"end")?;
    c.check("sparse.bin")?;
    c.write("sparse.bin", 5000, b"middle")?;
    c.check("sparse.bin")?;
    let d = c.rng.bytes(777);
    c.put("s2", &d, 4096)?;
    c.trunc("s2", 100)?;
    c.write("s2", 3000, b"x")?;
    c.check("s2")
}

fn rename(c: &mut Ctx) -> R {
    c.put("short.txt", b"one", 4096)?;
    c.rename("short.txt", "A much longer name for this file.txt")?;
    c.rename("A much longer name for this file.txt", "S.TXT")?;
    c.rename("S.TXT", "s.txt")?;
    c.rename("s.txt", "Ś.txt")?;
    c.put("other", b"two", 4096)?;
    want("rename onto existing", {
        let r = c.ino("");
        let root = r.unwrap();
        c.fs.rename(root, "other", root, "ś.TXT")
    }, Error::Exists)?;
    c.rename("other", "other renamed")?;
    c.check("Ś.txt")?;
    c.check("other renamed")
}

fn moves(c: &mut Ctx) -> R {
    c.mkdir("a")?;
    c.mkdir("a/b")?;
    c.mkdir("a/b/c")?;
    c.mkdir("z")?;
    c.put("a/b/c/file.txt", b"deep data", 4096)?;
    c.put("a/x.txt", b"x", 4096)?;
    c.rename("a/x.txt", "z/x moved.txt")?;
    c.rename("a/b", "z/b")?;
    c.rename("z/b/c", "c top")?;
    c.rename("c top", "a/c back")?;
    want("move into own subtree", {
        let a = c.ino("a").unwrap();
        let cb = c.ino("a/c back").unwrap();
        c.fs.rename(a, "c back", cb, "loop")
    }, Error::InvalidName)?;
    want("move dir into itself", {
        let root = c.ino("").unwrap();
        let a = c.ino("a").unwrap();
        c.fs.rename(root, "a", a, "a2")
    }, Error::InvalidName)?;
    let dirs = c.dirs();
    if let Some(d) = dirs.iter().find(|d| !d.starts_with('a') && !d.starts_with('z') && !d.contains('/')) {
        let to = format!("z/{}", split(d).1);
        c.rename(d, &to)?;
    }
    c.check("a/c back/file.txt")
}

fn remove(c: &mut Ctx) -> R {
    c.mkdir("rm")?;
    c.put("rm/a", b"aaa", 4096)?;
    let d = c.rng.bytes(300_000);
    c.put("rm/b", &d, 1 << 20)?;
    c.mkdir("rm/sub")?;
    want("rmdir non-empty", {
        let root = c.ino("").unwrap();
        c.fs.remove(root, "rm")
    }, Error::NotEmpty)?;
    want("remove missing", {
        let root = c.ino("").unwrap();
        c.fs.remove(root, "nope")
    }, Error::NotFound)?;
    c.remove("rm/a")?;
    c.remove("rm/b")?;
    c.remove("rm/sub")?;
    c.remove("rm")?;
    let files = c.files();
    for f in files.iter().take(3) {
        c.remove(f)?;
    }
    Ok(())
}

fn deep(c: &mut Ctx) -> R {
    let mut p = String::new();
    for i in 0..40 {
        p = if p.is_empty() { format!("level {i}") } else { format!("{p}/level {i}") };
        c.mkdir(&p)?;
        let d = c.rng.bytes(100 + i * 10);
        c.put(&format!("{p}/f{i}.dat"), &d, 4096)?;
    }
    c.check(&format!("{p}/f39.dat"))
}

fn many(c: &mut Ctx) -> R {
    let n = if c.bits == 12 { 300 } else { 1200 };
    c.mkdir("many")?;
    for i in 0..n {
        c.put(&format!("many/file number {i:05} with a long name.dat"), format!("{i}").as_bytes(), 4096)?;
    }
    for i in (0..n).step_by(3) {
        c.remove(&format!("many/file number {i:05} with a long name.dat"))?;
    }
    for i in 0..200 {
        c.put(&format!("many/new{i}.txt"), b"n", 4096)?;
    }
    for i in (1..n).step_by(7).filter(|i| i % 3 != 0) {
        c.rename(&format!("many/file number {i:05} with a long name.dat"), &format!("many/RENAMED{i}"))?;
    }
    let dir = c.ino("many").unwrap();
    let names = ok("list", c.fs.list(dir))?;
    let want_n = c.model.keys().filter(|k| k.starts_with("many/")).count();
    if names.len() != want_n {
        return Err(format!("many: {} entries, want {want_n}", names.len()));
    }
    Ok(())
}

fn names(c: &mut Ctx) -> R {
    let long: String = "L".repeat(200) + &"ż".repeat(55);
    let list = [
        "readme.txt",
        "UPPER.TXT",
        "MiXeD.TxT",
        "x",
        ".hidden",
        "a.b.c.d",
        "name with spaces . txt",
        "Zażółć gęślą jaźń",
        "日本語のファイル名.txt",
        "emoji 😀🎉.txt",
        "ŁÓDŹ łódź.TXT",
        "semi;colon=plus+[brackets]",
        "trailing~1.txt",
        "lower.TXT",
        "Upper2.txt",
        "12345678.123",
        "123456789.123",
        &long,
    ];
    c.mkdir("names")?;
    for n in list {
        c.put(&format!("names/{n}"), n.as_bytes(), 4096)?;
    }
    let dir = c.ino("names").unwrap();
    for n in list {
        for v in [n.to_uppercase(), n.to_lowercase()] {
            match c.fs.lookup(dir, &v) {
                Ok(_) => {}
                Err(e) if v.chars().any(|ch| ch as u32 > 0x17F) => {
                    let _ = e;
                }
                Err(e) => return Err(format!("lookup {v:?}: {e:?}")),
            }
        }
        want(&format!("create {n:?} again"), c.fs.create(dir, &n.to_uppercase(), false), Error::Exists)?;
    }
    let bad = ["bad.", "bad ", "a*b", "a:b", "a\\b", "a?b", "a<b", "a>b", "a|b", "a\"b", "", ".", "..", "tab\tname"];
    for b in bad {
        want(&format!("invalid {b:?}"), c.fs.create(dir, b, false), Error::InvalidName)?;
    }
    let too_long = "x".repeat(256);
    want("256 chars", c.fs.create(dir, &too_long, false), Error::InvalidName)?;
    let max = "y".repeat(255);
    c.put(&format!("names/{max}"), b"max", 4096)?;
    Ok(())
}

fn tails(c: &mut Ctx) -> R {
    if c.bits == 64 {
        c.mkdir("tails")?;
        for i in 0..40 {
            c.put(&format!("tails/Long File Name {i:02}.txt"), b"t", 4096)?;
        }
        let dir = c.ino("tails").unwrap();
        want("case twin", c.fs.create(dir, "LONG FILE NAME 00.TXT", false), Error::Exists)?;
        return Ok(());
    }
    c.mkdir("tails")?;
    for i in 0..40 {
        c.put(&format!("tails/Long File Name {i:02}.txt"), b"t", 4096)?;
    }
    let dir = c.ino("tails").unwrap();
    want("alias", c.fs.create(dir, "LONGFI~1.TXT", false), Error::Exists)?;
    let a = ok("alias lookup", c.fs.lookup(dir, "longfi~1.txt"))?;
    let b = ok("long lookup", c.fs.lookup(dir, "long file name 00.txt"))?;
    if a != b {
        return Err("alias resolves to another file".into());
    }
    c.put("tails/LONGFI~9.TXT", b"explicit", 4096)?;
    for i in 40..50 {
        c.put(&format!("tails/Long File Name {i:02}.txt"), b"t", 4096)?;
    }
    Ok(())
}

fn fill(c: &mut Ctx) -> R {
    let (total, free0) = ok("usage", c.fs.usage())?;
    c.create("filler")?;
    let ino = c.ino("filler").unwrap();
    let chunk = c.rng.bytes(256 << 10);
    let mut off = 0u64;
    loop {
        match c.fs.write(ino, off, &chunk) {
            Ok(0) => return Err("zero write".into()),
            Ok(n) => {
                c.sync()?;
                off += n as u64;
            }
            Err(Error::NoSpace) => break,
            Err(e) => return Err(format!("fill write: {e:?}")),
        }
        if off > total {
            return Err("wrote more than the volume".into());
        }
    }
    let mut data = Vec::new();
    while (data.len() as u64) < off {
        data.extend_from_slice(&chunk);
    }
    data.truncate(off as usize);
    c.model.insert("filler".into(), Item::File(data));
    let (_, free) = ok("usage", c.fs.usage())?;
    if free != 0 {
        return Err(format!("free {free} after NoSpace"));
    }
    c.put("tiny when full.txt", b"", 4096)?;
    c.check("filler")?;
    c.remove("filler")?;
    let (_, free1) = ok("usage", c.fs.usage())?;
    if free1 != free0 {
        return Err(format!("free {free1} after delete, was {free0}"));
    }
    c.put("after full.txt", b"still works", 4096)
}

fn root_full(c: &mut Ctx) -> R {
    let mut made = 0;
    let root = c.ino("").unwrap();
    let limit = if c.bits >= 32 { 600 } else { 5000 };
    for i in 0..limit {
        let name = format!("root entry {i:04} long.txt");
        match c.fs.create(root, &name, false) {
            Ok(_) => {
                c.sync()?;
                c.model.insert(name, Item::File(Vec::new()));
                made += 1;
            }
            Err(Error::NoSpace) if c.bits < 32 => break,
            Err(e) => return Err(format!("root create {i}: {e:?}")),
        }
    }
    if made == 0 {
        return Err("no root entries".into());
    }
    if c.bits < 32 {
        want("short name in full root", c.fs.create(root, "X", false), Error::NoSpace).or_else(|e| {
            if c.fs.lookup(root, "X").is_ok() {
                c.model.insert("X".into(), Item::File(Vec::new()));
                Ok(())
            } else {
                Err(e)
            }
        })?;
    }
    let victim = "root entry 0003 long.txt";
    c.remove(victim)?;
    c.put("reuse.txt", b"reused slot", 4096)
}

fn mtime(c: &mut Ctx) -> R {
    c.put("m1.txt", b"m", 4096)?;
    c.mkdir("mdir")?;
    for (p, t) in [("m1.txt", 1_600_000_000u64), ("mdir", 1_000_000_000), ("m1.txt", 1_700_000_001)] {
        let ino = c.ino(p).unwrap();
        ok("set_mtime", c.fs.set_mtime(ino, t))?;
        c.sync()?;
        let got = ok("meta", c.fs.meta(ino))?.mtime;
        let want = if c.bits == 64 { t } else { t - t % 2 };
        if got != want {
            return Err(format!("{p}: mtime {got} want {want}"));
        }
        c.mtimes.insert(p.into(), want);
    }
    Ok(())
}

fn errors(c: &mut Ctx) -> R {
    c.mkdir("e")?;
    c.put("e/f", b"f", 4096)?;
    let d = c.ino("e").unwrap();
    let f = c.ino("e/f").unwrap();
    want("write dir", c.fs.write(d, 0, b"x"), Error::IsDirectory)?;
    want("read dir", c.fs.read(d, 0, &mut [0u8; 4]), Error::IsDirectory)?;
    want("list file", c.fs.list(f), Error::NotDirectory)?;
    want("lookup in file", c.fs.lookup(f, "x"), Error::NotDirectory)?;
    want("create in file", c.fs.create(f, "x", false), Error::NotDirectory)?;
    want("truncate dir", c.fs.truncate(d, 0), Error::IsDirectory)?;
    if c.bits == 64 {
        want("no space", c.fs.truncate(f, 1 << 40), Error::NoSpace)?;
        want("no space write", c.fs.write(f, 1 << 40, b"x"), Error::NoSpace)?;
    } else {
        want("too big", c.fs.write(f, 0xFFFF_FFFF, b"x"), Error::TooBig)?;
        want("too big truncate", c.fs.truncate(f, 1 << 32), Error::TooBig)?;
    }
    want("dead ino", c.fs.meta(999_999), Error::NotFound)?;
    c.remove("e/f")?;
    want("removed ino", c.fs.meta(f), Error::NotFound)?;
    want("write removed", c.fs.write(f, 0, b"x"), Error::NotFound)?;
    let root = c.ino("").unwrap();
    if ok("lookup ..", c.fs.lookup(d, ".."))? != root {
        return Err(".. lookup".into());
    }
    Ok(())
}

fn rmdir_tree(c: &mut Ctx) -> R {
    let free0 = c.free();
    c.mkdir("tree")?;
    for i in 0..5 {
        c.mkdir(&format!("tree/d{i}"))?;
        for j in 0..8 {
            let n = c.rng.below(20_000) as usize;
            let d = c.rng.bytes(n);
            c.put(&format!("tree/d{i}/file {j}.bin"), &d, 8192)?;
        }
    }
    for i in 0..5 {
        for j in 0..8 {
            c.remove(&format!("tree/d{i}/file {j}.bin"))?;
        }
        c.remove(&format!("tree/d{i}"))?;
    }
    c.remove("tree")?;
    if c.free() != free0 {
        return Err(format!("free {} want {free0}", c.free()));
    }
    Ok(())
}

fn dir_grow(c: &mut Ctx) -> R {
    c.mkdir("grow")?;
    let n = if c.bits == 12 { 60 } else { 250 };
    for i in 0..n {
        let name = format!("{i:04}{}", "n".repeat(251));
        c.put(&format!("grow/{name}"), b"g", 4096)?;
    }
    let dir = c.ino("grow").unwrap();
    let got = ok("list", c.fs.list(dir))?.len();
    if got != n {
        return Err(format!("grow: {got} entries"));
    }
    Ok(())
}

fn random(c: &mut Ctx, seed: u64) -> R {
    c.rng.0 ^= seed;
    for step in 0..300 {
        let files = c.files();
        let dirs: Vec<String> = std::iter::once(String::new()).chain(c.dirs()).collect();
        let r = c.rng.below(100);
        let dir = c.rng.pick(&dirs).clone();
        let name = format!("{} {}", ["file", "Data", "x", "Résumé", "长"][c.rng.below(5) as usize], c.rng.below(1000));
        let path = crate::util::join(&dir, &name);
        let exists = c.model.keys().any(|k| k.to_lowercase() == path.to_lowercase());
        let res = match r {
            0..=24 if !exists => {
                let n = c.rng.below(50_000) as usize;
                let d = c.rng.bytes(n);
                {
                    let chunk = 1 + c.rng.below(70_000) as usize;
                    c.put(&path, &d, chunk)
                }
            }
            25..=34 if !exists => c.mkdir(&path),
            35..=54 if !files.is_empty() => {
                let f = c.rng.pick(&files).clone();
                let len = match c.model.get(&f) {
                    Some(Item::File(v)) => v.len() as u64,
                    _ => 0,
                };
                let off = c.rng.below(len + 20_000);
                let n = c.rng.below(40_000) as usize + 1;
                let d = c.rng.bytes(n);
                c.write(&f, off, &d)
            }
            55..=64 if !files.is_empty() => {
                let f = c.rng.pick(&files).clone();
                let s = c.rng.below(60_000);
                c.trunc(&f, s)
            }
            65..=79 if !files.is_empty() && !exists => {
                let f = c.rng.pick(&files).clone();
                c.rename(&f, &path)
            }
            80..=94 if !files.is_empty() => {
                let f = c.rng.pick(&files).clone();
                c.remove(&f)
            }
            95..=99 if dirs.len() > 1 => {
                let d = c.rng.pick(&dirs[1..]).clone();
                let empty = !c.model.keys().any(|k| k.starts_with(&format!("{d}/")));
                if empty { c.remove(&d) } else { Ok(()) }
            }
            _ => Ok(()),
        };
        res.map_err(|e| format!("step {step}: {e}"))?;
    }
    for f in c.files() {
        c.check(&f)?;
    }
    Ok(())
}

fn random1(c: &mut Ctx) -> R {
    random(c, 0x1111)
}

fn random2(c: &mut Ctx) -> R {
    random(c, 0x2222_2222)
}

fn random3(c: &mut Ctx) -> R {
    random(c, 0x3333_3333_3333)
}
