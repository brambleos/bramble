use std::path::Path;

use crate::block::{FileDev, Handle, Mem};
use crate::fs::{self, part};
use crate::fs::part::PartKind;
use crate::img::{self, Attached};
use crate::suites::Report;
use crate::util::{Item, Rng, Tree, diff, fs_tree, read_all, resolve, scratch, sh, write_tree};

fn guid(s: &str) -> [u8; 16] {
    let h: Vec<u8> = s.bytes().filter(|c| *c != b'-').collect::<Vec<_>>().chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap()).collect();
    [h[3], h[2], h[1], h[0], h[5], h[4], h[7], h[6], h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]
}

const EFI: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
pub const BASIC: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
pub const LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

fn put32(d: &mut [u8], o: usize, v: u32) {
    d[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(d: &mut [u8], o: usize, v: u64) {
    d[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn gpt(bs: usize, blocks: u64, parts: &[(&str, u64, u64, &str)]) -> Vec<u8> {
    let mut d = vec![0u8; bs * blocks as usize];
    d[446 + 4] = 0xEE;
    put32(&mut d, 446 + 8, 1);
    put32(&mut d, 446 + 12, (blocks - 1).min(0xFFFF_FFFF) as u32);
    d[510] = 0x55;
    d[511] = 0xAA;
    let mut ents = vec![0u8; 128 * 128];
    for (i, (t, first, last, name)) in parts.iter().enumerate() {
        let e = &mut ents[i * 128..(i + 1) * 128];
        e[..16].copy_from_slice(&guid(t));
        e[16..32].copy_from_slice(&[i as u8 + 1; 16]);
        put64(e, 32, *first);
        put64(e, 40, *last);
        for (k, u) in name.encode_utf16().enumerate() {
            e[56 + k * 2..58 + k * 2].copy_from_slice(&u.to_le_bytes());
        }
    }
    let ecrc = part::crc32(&ents);
    let eblocks = (ents.len() as u64).div_ceil(bs as u64);
    for (me, alt, at) in [(1u64, blocks - 1, 2u64), (blocks - 1, 1, blocks - 1 - eblocks)] {
        let o = at as usize * bs;
        d[o..o + ents.len()].copy_from_slice(&ents);
        let mut h = vec![0u8; 92];
        h[..8].copy_from_slice(b"EFI PART");
        put32(&mut h, 8, 0x0001_0000);
        put32(&mut h, 12, 92);
        put64(&mut h, 24, me);
        put64(&mut h, 32, alt);
        put64(&mut h, 40, 2 + eblocks);
        put64(&mut h, 48, blocks - 2 - eblocks);
        h[56..72].copy_from_slice(&[0x42; 16]);
        put64(&mut h, 72, at);
        put32(&mut h, 80, 128);
        put32(&mut h, 84, 128);
        put32(&mut h, 88, ecrc);
        let c = part::crc32(&h);
        put32(&mut h, 16, c);
        let o = me as usize * bs;
        d[o..o + 92].copy_from_slice(&h);
    }
    d
}

pub fn mbr_entry(d: &mut [u8], base: usize, i: usize, t: u8, start: u32, count: u32) {
    let o = base + 446 + i * 16;
    d[o + 4] = t;
    put32(d, o + 8, start);
    put32(d, o + 12, count);
    d[base + 510] = 0x55;
    d[base + 511] = 0xAA;
}

fn scan(d: Vec<u8>, bs: usize) -> Vec<part::Partition> {
    part::scan(&Mem::new(d, bs).handle())
}

fn shape(v: &[part::Partition]) -> Vec<(u32, u64, u64, PartKind)> {
    v.iter().map(|p| (p.index, p.start, p.blocks, p.kind)).collect()
}

pub fn part_suite(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "parts");
    let fat4k = dir.join("fat4k.img");
    let fat512 = dir.join("fat512.img");
    img::newfs_fat(&fat4k, 32, 300, 4096, Some(1), "INNER").unwrap();
    img::newfs_fat(&fat512, 16, 32, 512, None, "INNER").unwrap();
    let inner4k = std::fs::read(&fat4k).unwrap();
    let inner512 = std::fs::read(&fat512).unwrap();
    let blocks = 100_000u64;
    let fat_blocks = (inner4k.len() / 4096) as u64;
    let layout = [(EFI, 6, 2053, "EFI system"), (BASIC, 2054, 2053 + fat_blocks, "Data ż"), (LINUX, 2054 + fat_blocks, blocks - 100, "")];
    let mut d = gpt(4096, blocks, &layout);
    d[2054 * 4096..2054 * 4096 + inner4k.len()].copy_from_slice(&inner4k);
    let want = vec![(1, 6, 2048, PartKind::Efi), (2, 2054, fat_blocks, PartKind::Fat), (3, 2054 + fat_blocks, blocks - 100 - 2054 - fat_blocks + 1, PartKind::Linux)];
    let got = scan(d.clone(), 4096);
    rep.check("gpt 4096-byte blocks: three partitions, kinds and names", if shape(&got) == want && got[1].name.as_deref() == Some("Data ż") && got[2].name.is_none() { Ok(()) } else { Err(format!("{got:?}")) });
    let h = Mem::new(d.clone(), 4096).handle();
    let r = fs::mount_any(h, 2054, fat_blocks, false).map_err(|e| format!("{e:?}")).and_then(|mut f| {
        let root = f.root();
        let ino = f.create(root, "inside gpt.txt", false).map_err(|e| format!("{e:?}"))?;
        f.write(ino, 0, b"gpt").map_err(|e| format!("{e:?}"))?;
        f.sync().map_err(|e| format!("{e:?}"))?;
        if f.label() != "INNER" { Err(format!("label {}", f.label())) } else { Ok(()) }
    });
    rep.check("gpt 4096-byte blocks: mount FAT32 (4096-byte sectors) inside and write", r);
    let mut bad = d.clone();
    bad[4096 + 16] ^= 1;
    rep.check("gpt: primary header CRC broken, backup header used", if shape(&scan(bad, 4096)) == want { Ok(()) } else { Err("mismatch".into()) });
    let mut bad = d.clone();
    bad[2 * 4096 + 40] ^= 1;
    rep.check("gpt: primary entry array CRC broken, backup array used", if shape(&scan(bad.clone(), 4096)) == want { Ok(()) } else { Err("mismatch".into()) });
    let last = (blocks - 1) as usize * 4096;
    bad[last + 20] ^= 1;
    rep.check("gpt: both headers bad, no partitions", if scan(bad, 4096).is_empty() { Ok(()) } else { Err("found partitions".into()) });
    let d512 = gpt(512, 200_000, &[(BASIC, 2048, 2047 + (inner512.len() / 512) as u64, "x")]);
    let mut d512 = d512;
    d512[2048 * 512..2048 * 512 + inner512.len()].copy_from_slice(&inner512);
    let got = scan(d512, 512);
    rep.check("gpt 512-byte blocks: basic data partition sniffed as FAT", if got.len() == 1 && got[0].kind == PartKind::Fat { Ok(()) } else { Err(format!("{got:?}")) });

    let n = 300_000usize;
    let mut m = vec![0u8; n * 512];
    let f16 = (inner512.len() / 512) as u32;
    mbr_entry(&mut m, 0, 0, 0x06, 2048, f16);
    mbr_entry(&mut m, 0, 1, 0x0F, 100_000, 150_000);
    mbr_entry(&mut m, 0, 2, 0x83, 260_000, 50_000);
    m[2048 * 512..2048 * 512 + inner512.len()].copy_from_slice(&inner512);
    let ext = 100_000usize;
    let mut ebr = ext;
    let logical = [(0x0Bu8, 63u32, 10_000u32), (0x83, 63, 20_000), (0x07, 63, 5000)];
    for (i, (t, rel, cnt)) in logical.iter().enumerate() {
        mbr_entry(&mut m, ebr * 512, 0, *t, *rel, *cnt);
        if i + 1 < logical.len() {
            let next = (ebr - ext) + 30_000;
            mbr_entry(&mut m, ebr * 512, 1, 0x05, next as u32, 30_000);
            ebr = ext + next;
        }
    }
    let got = scan(m.clone(), 512);
    let want = vec![
        (1, 2048, f16 as u64, PartKind::Fat),
        (5, 100_063, 10_000, PartKind::Fat),
        (6, 130_063, 20_000, PartKind::Linux),
        (7, 160_063, 5000, PartKind::Ntfs),
        (3, 260_000, 40_000, PartKind::Other),
    ];
    let mut gs = shape(&got);
    gs.sort_by_key(|p| p.1);
    let mut ws = want.clone();
    ws.sort_by_key(|p| p.1);
    ws[4].2 = 40_000;
    ws[4].3 = PartKind::Linux;
    rep.check("mbr: primary, extended with 3 logical (numbered 5-7), clipped last partition", if gs == ws { Ok(()) } else { Err(format!("{gs:?}")) });
    let mut lp = m.clone();
    let third = ext + 60_000;
    mbr_entry(&mut lp, third * 512, 1, 0x05, 0, 0);
    put32(&mut lp, third * 512 + 446 + 16 + 8, 30_000);
    rep.check("mbr: EBR chain that loops back terminates", if scan(lp, 512).len() <= 5 { Ok(()) } else { Err("too many".into()) });
    let mut self_loop = m.clone();
    put32(&mut self_loop, ext * 512 + 446 + 16 + 8, 0);
    self_loop[ext * 512 + 446 + 16 + 4] = 0x05;
    put32(&mut self_loop, ext * 512 + 446 + 16 + 12, 1);
    rep.check("mbr: EBR pointing at the start of the chain terminates", if scan(self_loop, 512).len() <= 5 { Ok(()) } else { Err("too many".into()) });
    let got = scan(inner512.clone(), 512);
    rep.check("no table: FAT volume at block 0 is one partition", if shape(&got) == vec![(0, 0, (inner512.len() / 512) as u64, PartKind::Fat)] { Ok(()) } else { Err(format!("{got:?}")) });
    rep.check("blank disk: no partitions", if scan(vec![0u8; 1 << 20], 512).is_empty() { Ok(()) } else { Err("found".into()) });
    let mut rng = Rng(99);
    let mut panics = 0;
    for i in 0..20_000 {
        let mut x = if i % 2 == 0 { d.clone() } else { m.clone() };
        let bs = if i % 2 == 0 { 4096 } else { 512 };
        for _ in 0..1 + rng.below(12) {
            let hot = [0usize, 446, 510, 4096, 8192, 8192 + 128, ext * 512 + 446, (blocks as usize - 1) * 4096];
            let o = (hot[rng.below(hot.len() as u64) as usize] + rng.below(160) as usize).min(x.len() - 1);
            x[o] = rng.next() as u8;
        }
        let h: Handle = Mem::new(x, bs).handle();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for p in part::scan(&h) {
                if let Ok(mut f) = fs::mount_any(h.clone(), p.start, p.blocks, true) {
                    let r = f.root();
                    let _ = f.list(r);
                }
            }
        }))
        .is_err()
        {
            panics += 1;
        }
    }
    rep.check("partition table fuzz: 20000 corrupted MBR/GPT tables", if panics == 0 { Ok(()) } else { Err(format!("{panics} panics")) });
}

pub fn exfat_extra(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "exfat");
    let mp = work.join("mnt");
    let path = dir.join("big.img");
    if let Err(e) = img::hdi(&path, "ExFAT", "NONE", 6 << 10, "BIGEX") {
        rep.bad("exfat big image", &e);
        return;
    }
    let src = scratch(work, "bigsrc");
    let big = src.join("huge.bin");
    {
        use std::io::Write;
        let mut f = std::io::BufWriter::new(std::fs::File::create(&big).unwrap());
        let mut block = vec![0u8; 1 << 20];
        for i in 0..4200u32 {
            for (j, c) in block.chunks_mut(4).enumerate() {
                c.copy_from_slice(&(i.wrapping_mul(0x9E37_79B9) ^ j as u32).to_le_bytes());
            }
            f.write_all(&block).unwrap();
        }
    }
    let mut rng = Rng(5);
    let mut small = Tree::new();
    for i in 0..400 {
        small.insert(format!("frag {i:03}.bin"), Item::File(rng.bytes(3000 + i * 50)));
    }
    write_tree(&src.join("first"), &small);
    let r = (|| -> Result<(), String> {
        let a = Attached::new(&path, &mp, false)?;
        sh("cp", &["-RXp", src.join("first").to_str().unwrap(), a.mp.to_str().unwrap()]);
        for i in (0..400).step_by(2) {
            std::fs::remove_file(a.mp.join(format!("first/frag {i:03}.bin"))).map_err(|e| e.to_string())?;
        }
        drop(a);
        let a = Attached::new(&path, &mp, false)?;
        let frag = rng.bytes(700_000);
        std::fs::write(a.mp.join("fragmented.bin"), &frag).map_err(|e| e.to_string())?;
        let (ok, out) = sh("cp", &["-Xp", big.to_str().unwrap(), a.mp.to_str().unwrap()]);
        drop(a);
        if !ok {
            return Err(out);
        }
        img::fsck(&path, true)?;
        let dev = FileDev::open(&path, 512);
        let h = Handle::new(Box::new(dev));
        let n = h.info.blocks;
        let mut f = fs::mount_any(h, 0, n, true).map_err(|e| format!("{e:?}"))?;
        let root = f.root();
        let ino = f.lookup(root, "HUGE.BIN").map_err(|e| format!("{e:?}"))?;
        let m = f.meta(ino).map_err(|e| format!("{e:?}"))?;
        if m.size != 4200 << 20 {
            return Err(format!("size {}", m.size));
        }
        let want_t = std::fs::metadata(&big).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        if m.mtime.abs_diff(want_t) > 2 {
            return Err(format!("exFAT mtime {} want {want_t}", m.mtime));
        }
        let mut buf = vec![0u8; 1 << 20];
        for i in [0u32, 1, 2047, 4095, 4096, 4097, 4199] {
            let n = f.read(ino, i as u64 * (1 << 20), &mut buf).map_err(|e| format!("{e:?}"))?;
            if n != buf.len() {
                return Err(format!("short read {n}"));
            }
            for (j, c) in buf.chunks(4).enumerate() {
                if c != (i.wrapping_mul(0x9E37_79B9) ^ j as u32).to_le_bytes() {
                    return Err(format!("huge.bin differs in MiB {i}"));
                }
            }
        }
        let ino = f.lookup(root, "fragmented.bin").map_err(|e| format!("{e:?}"))?;
        let got = crate::util::read_all(&mut *f, ino, 700_000).map_err(|e| format!("{e:?}"))?;
        if got != frag {
            return Err("fragmented.bin differs".into());
        }
        let first = f.lookup(root, "first").map_err(|e| format!("{e:?}"))?;
        let entries = f.list(first).map_err(|e| format!("{e:?}"))?;
        // macOS leaves `._` AppleDouble shadows behind; only the real files count.
        if entries.iter().filter(|(n, _)| !n.starts_with("._")).count() != 200 {
            return Err(format!("first/ count {} (want 200)", entries.len()));
        }
        Ok(())
    })();
    rep.check("exfat: 4.1 GiB file, file written after deletes, UTC mtimes read correctly", r);
    let r = (|| -> Result<(), String> {
        let e = |x: crate::fs::Error| format!("{x:?}");
        let head = rng.bytes(1 << 20);
        let size = 9u64 << 29;
        {
            let dev = FileDev::open(&path, 512);
            let h = Handle::new(Box::new(dev));
            let n = h.info.blocks;
            let mut f = fs::mount_any(h, 0, n, false).map_err(e)?;
            let root = f.root();
            f.remove(root, "huge.bin").map_err(e)?;
            let ino = f.create(root, "over 4 GiB.bin", false).map_err(e)?;
            f.truncate(ino, size).map_err(e)?;
            f.write(ino, 0, &head).map_err(e)?;
            f.sync().map_err(e)?;
            let m = f.meta(ino).map_err(e)?;
            if m.size != size {
                return Err(format!("size {}", m.size));
            }
        }
        img::fsck(&path, true)?;
        let a = Attached::new(&path, &mp, true)?;
        let p = a.mp.join("over 4 GiB.bin");
        let len = std::fs::metadata(&p).map_err(|x| x.to_string())?.len();
        if len != size {
            return Err(format!("macOS size {len}"));
        }
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(&p).map_err(|x| x.to_string())?;
        let mut got = vec![0u8; 1 << 20];
        f.read_exact(&mut got).map_err(|x| x.to_string())?;
        if got != head {
            return Err("macOS: head differs".into());
        }
        let mut mid = vec![1u8; 4096];
        f.seek(SeekFrom::Start(3 << 30)).map_err(|x| x.to_string())?;
        f.read_exact(&mut mid).map_err(|x| x.to_string())?;
        if mid.iter().any(|&x| x != 0) {
            return Err("macOS: gap not zero".into());
        }
        let mut tail = [1u8; 5];
        f.seek(SeekFrom::Start(size - 5)).map_err(|x| x.to_string())?;
        f.read_exact(&mut tail).map_err(|x| x.to_string())?;
        if tail != [0u8; 5] {
            return Err("macOS: tail not zero".into());
        }
        Ok(())
    })();
    rep.check("exfat: driver grows a file to 4.5 GiB over deleted data (valid length 1 MiB), fsck clean, macOS reads the head and zeros past the valid length", r);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_file(&path);
}

fn fat32_runs(d: &[u8], short: &[u8; 11]) -> usize {
    let l16 = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]) as usize;
    let l32 = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]) as usize;
    let (bps, spc, res, nf, fsz) = (l16(11), d[13] as usize, l16(14), d[16] as usize, l32(36));
    let fat = res * bps;
    let heap = (res + nf * fsz) * bps;
    let next = |c: usize| l32(fat + c * 4) & 0x0FFF_FFFF;
    let chain = |mut c: usize| {
        let mut v = Vec::new();
        while (2..0x0FFF_FFF7).contains(&c) && v.len() < 1 << 20 {
            v.push(c);
            c = next(c);
        }
        v
    };
    for c in chain(l32(44)) {
        let o = heap + (c - 2) * spc * bps;
        for e in d[o..o + spc * bps].chunks(32) {
            if e[..4] == short[..4] && e[8..11] == short[8..11] && e[11] != 0x0F {
                let v = chain((l16_at(e, 20) << 16) | l16_at(e, 26));
                return 1 + v.windows(2).filter(|w| w[1] != w[0] + 1).count();
            }
        }
    }
    0
}

fn l16_at(e: &[u8], o: usize) -> usize {
    u16::from_le_bytes([e[o], e[o + 1]]) as usize
}

pub fn fat_fragmented(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "frag");
    let mp = work.join("mnt");
    let path = dir.join("frag.img");
    let r = (|| -> Result<(), String> {
        img::newfs_fat(&path, 32, 128, 512, Some(1), "FRAG")?;
        let mut rng = Rng(77);
        let mut want = Tree::new();
        let a = Attached::new(&path, &mp, false)?;
        for i in 0..300 {
            std::fs::write(a.mp.join(format!("f{i}")), rng.bytes(1500)).map_err(|e| e.to_string())?;
        }
        drop(a);
        let a = Attached::new(&path, &mp, false)?;
        for i in (0..300).step_by(2) {
            std::fs::remove_file(a.mp.join(format!("f{i}"))).map_err(|e| e.to_string())?;
        }
        drop(a);
        let a = Attached::new(&path, &mp, false)?;
        let big = rng.bytes(400_000);
        std::fs::write(a.mp.join("scattered.bin"), &big).map_err(|e| e.to_string())?;
        drop(a);
        img::fsck(&path, false)?;
        want.insert("scattered.bin".into(), Item::File(big));
        let data = std::fs::read(&path).unwrap();
        let runs = fat32_runs(&data, b"SCATTE~1BIN");
        if runs < 20 {
            return Err(format!("macOS wrote scattered.bin in {runs} runs, want a fragmented file"));
        }
        let (mem, mut f) = crate::suites::mount_image(data, 512, true)?;
        let got = fs_tree(&mut *f).map_err(|e| format!("{e:?}"))?;
        let mut sub: Tree = got.into_iter().filter(|(k, _)| k == "scattered.bin").collect();
        diff(&want, &sub)?;
        let root = f.root();
        let ino = f.lookup(root, "scattered.bin").map_err(|e| format!("{e:?}"))?;
        let extra = rng.bytes(300_000);
        f.write(ino, 400_000, &extra).map_err(|e| format!("{e:?}"))?;
        f.truncate(ino, 123_457).map_err(|e| format!("{e:?}"))?;
        f.sync().map_err(|e| format!("{e:?}"))?;
        if let Some(Item::File(v)) = sub.get_mut("scattered.bin") {
            v.truncate(123_457);
        }
        drop(f);
        std::fs::write(&path, mem.data()).map_err(|e| e.to_string())?;
        img::fsck(&path, false)?;
        let (_, mut f) = crate::suites::mount_image(mem.data(), 512, false)?;
        let got: Tree = fs_tree(&mut *f).map_err(|e| format!("{e:?}"))?.into_iter().filter(|(k, _)| k == "scattered.bin").collect();
        diff(&sub, &got)
    })();
    rep.check("fat32: macOS-fragmented file (20+ runs) read, extended, truncated, fsck clean", r);
    let _ = std::fs::remove_file(&path);
}

pub fn cross_links(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "cross");
    let path = dir.join("x.img");
    let r = (|| -> Result<(), String> {
        let e = |e: crate::fs::Error| format!("{e:?}");
        img::newfs_fat(&path, 16, 32, 512, None, "CROSS")?;
        let data = std::fs::read(&path).unwrap();
        let mut rng = Rng(3);
        let body = rng.bytes(50_000);
        let (mem, mut f) = crate::suites::mount_image(data, 512, true)?;
        let root = f.root();
        let a = f.create(root, "A.BIN", false).map_err(e)?;
        f.write(a, 0, &body).map_err(e)?;
        f.create(root, "ZZ", false).map_err(e)?;
        f.sync().map_err(e)?;
        drop(f);
        let mut d = mem.data();
        let find = |d: &[u8], n: &[u8; 11]| (0..d.len()).step_by(32).find(|&o| &d[o..o + 11] == n).unwrap();
        let ao = find(&d, b"A       BIN");
        let zo = find(&d, b"ZZ         ");
        let mut ent = d[ao..ao + 32].to_vec();
        ent[..11].copy_from_slice(b"ZZ         ");
        d[zo..zo + 32].copy_from_slice(&ent);
        for victim in ["ZZ", "A.BIN"] {
            let (mem, mut f) = crate::suites::mount_image(d.clone(), 512, true)?;
            let root = f.root();
            if f.list(root).map_err(e)?.len() != 2 {
                return Err("list".into());
            }
            let v = f.lookup(root, victim).map_err(e)?;
            let keep = f.lookup(root, if victim == "ZZ" { "A.BIN" } else { "ZZ" }).map_err(e)?;
            if f.write(v, 60_000, b"x") != Err(crate::fs::Error::Io) || f.truncate(keep, 10) != Err(crate::fs::Error::Io) {
                return Err("write to a cross-linked file was allowed".into());
            }
            let (_, free0) = f.usage().map_err(e)?;
            f.remove(root, victim).map_err(e)?;
            f.sync().map_err(e)?;
            let (_, free1) = f.usage().map_err(e)?;
            if free1 != free0 {
                return Err(format!("removing {victim} freed shared clusters"));
            }
            if crate::util::read_all(&mut *f, keep, 50_000).map_err(e)? != body {
                return Err("survivor changed".into());
            }
            drop(f);
            std::fs::write(&path, mem.data()).map_err(|e| e.to_string())?;
            img::fsck(&path, false).map_err(|m| format!("after removing {victim}: {m}"))?;
        }
        Ok(())
    })();
    rep.check("fat16: cross-linked pair: writes refused, removing either one keeps the other intact, fsck clean", r);
}

pub fn saved_suite(rep: &mut Report) {
    use crate::saved;

    // The stick, as mkstick.py lays it out: one GPT EFI partition from
    // 2048 to the end.
    let n = 1_048_576u64;
    // GPT partitions are start-to-last-inclusive: from 2048 to n-2 is
    // n - 2049 blocks.
    let size = n - 2049;
    let parts = scan(gpt(512, n, &[(EFI, 2048, n - 2, "BRAMBLE")]), 512);
    rep.check("saved: the stick scans to its one partition", if parts.len() == 1 && parts[0].start == 2048 && parts[0].blocks == size {
        Ok(())
    } else {
        Err(format!("{parts:?}"))
    });

    saved::set(saved::KIND_GPT, 1, 2048, size, &[1; 16]);
    rep.check("saved: the GPT boot partition is known and matches", if saved::known() && saved::range() == (2048, size) && saved::match_partition(&parts) == Some(0) {
        Ok(())
    } else {
        Err("no match".into())
    });

    saved::set(saved::KIND_GPT, 1, 2049, size, &[1; 16]);
    rep.check("saved: a shifted start is not the boot partition", if saved::match_partition(&parts).is_none() {
        Ok(())
    } else {
        Err("matched".into())
    });
    saved::set(saved::KIND_GPT, 1, 2048, size - 1, &[1; 16]);
    rep.check("saved: a different size is not the boot partition", if saved::match_partition(&parts).is_none() {
        Ok(())
    } else {
        Err("matched".into())
    });

    // `gpt` gives the first partition the GUID 01 01 ...
    saved::set(saved::KIND_GPT, 1, 2048, size, &[7; 16]);
    rep.check("saved: another disk of the same size is not the boot disk", if saved::match_partition(&parts).is_none() {
        Ok(())
    } else {
        Err("matched".into())
    });
    saved::set(saved::KIND_GPT, 1, 2048, size, &[0; 16]);
    rep.check("saved: a record without a GUID matches by range and number", if saved::match_partition(&parts) == Some(0) {
        Ok(())
    } else {
        Err("no match".into())
    });

    saved::set(saved::KIND_NONE, 0, 0, 0, &[0; 16]);
    rep.check("saved: an unknown boot never claims a device", if !saved::known() && saved::match_partition(&parts).is_none() {
        Ok(())
    } else {
        Err("matched".into())
    });

    // An MBR stick: the firmware numbers table entries, the scanner
    // numbers partitions, so the match is by range only.
    let m = 200_000u64;
    let mut d = vec![0u8; m as usize * 512];
    mbr_entry(&mut d, 0, 3, 0x0C, 2048, m as u32 - 2048);
    let parts = scan(d, 512);
    rep.check("saved: the MBR stick scans to its one partition", if parts.len() == 1 && parts[0].start == 2048 && parts[0].blocks == m - 2048 {
        Ok(())
    } else {
        Err(format!("{parts:?}"))
    });
    saved::set(saved::KIND_MBR, 3, 2048, m - 2048, &[0; 16]);
    rep.check("saved: the MBR boot partition matches by range", if saved::match_partition(&parts) == Some(0) {
        Ok(())
    } else {
        Err("no match".into())
    });
}

/// A file that grows the way the file layer lets it: room first, then the data in pieces of
/// 64 KiB. Nothing may be written twice, and what was not written must not be in the file.
pub fn growing(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "growing");
    for (label, bits, spc) in [("32 KiB clusters", 16, 64), ("4 KiB clusters", 32, 8)] {
        let path = dir.join("g.img");
        if let Err(e) = img::newfs_fat(&path, bits, 600, 512, Some(spc), "GROW") {
            rep.bad("growing image", &e);
            return;
        }
        let mut base = std::fs::read(&path).unwrap();
        // What the disk held before, so that a gap that was not cleared shows.
        let from = base.len() / 2;
        base[from..].fill(0xEE);
        let (mem, mut f) = super::suites::mount_image(base, 512, true).unwrap();
        let mut rng = crate::util::Rng(7);
        let want = rng.bytes((40 << 20) + 777);
        let root = f.root();
        let r = (|| -> Result<(), String> {
            let e = |e: crate::fs::Error| format!("{e:?}");
            let ino = f.create(root, "big.bin", false).map_err(e)?;
            let before = mem.0.lock().unwrap().wbytes;
            for (i, piece) in want.chunks(512 << 10).enumerate() {
                let at = (i * (512 << 10)) as u64;
                f.make_room(ino, at, at + piece.len() as u64).map_err(e)?;
                for (k, part) in piece.chunks(64 << 10).enumerate() {
                    let n = f.write(ino, at + (k * (64 << 10)) as u64, part).map_err(e)?;
                    if n != part.len() {
                        return Err(format!("only {n} bytes taken"));
                    }
                }
            }
            let data = mem.0.lock().unwrap().wbytes - before;
            f.sync().map_err(e)?;
            if data > want.len() as u64 * 11 / 10 {
                return Err(format!("{data} bytes written for {}", want.len()));
            }
            // A gap: half a page further on, then one byte.
            let gap = f.create(root, "gap.bin", false).map_err(e)?;
            f.write(gap, 0, b"start").map_err(e)?;
            f.make_room(gap, 200_003, 200_010).map_err(e)?;
            f.write(gap, 200_003, b"the end").map_err(e)?;
            let mut all = b"start".to_vec();
            all.resize(200_003, 0);
            all.extend_from_slice(b"the end");
            f.sync().map_err(e)?;
            std::fs::write(&path, mem.data()).unwrap();
            img::fsck(&path, false)?;
            let (_, mut g) = super::suites::mount_image(mem.data(), 512, false)?;
            for (name, want) in [("big.bin", &want), ("gap.bin", &all)] {
                let ino = resolve(&mut *g, name).map_err(e)?;
                let size = g.meta(ino).map_err(e)?.size;
                if read_all(&mut *g, ino, size).map_err(e)? != *want {
                    return Err(format!("{name} came back different"));
                }
            }
            Ok(())
        })();
        rep.check(&format!("a growing file is written once ({label})"), r);
    }
}
