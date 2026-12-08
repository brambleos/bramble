use std::path::Path;

use crate::fs::Error;
use crate::img;
use crate::recover::{Stats, run_check};
use crate::suites::{Report, mount_image};
use crate::util::{Rng, read_all, resolve, scratch};

fn e(x: Error) -> String {
    format!("{x:?}")
}

fn le16(d: &[u8], o: usize) -> usize {
    u16::from_le_bytes([d[o], d[o + 1]]) as usize
}

fn le32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

fn put32(d: &mut [u8], o: usize, v: u32) {
    d[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn set_sum(b: &[u8]) -> u16 {
    b.iter().enumerate().filter(|&(i, _)| i != 2 && i != 3).fold(0u16, |s, (_, &x)| s.rotate_right(1).wrapping_add(x as u16))
}

struct Ex {
    sec: usize,
    cs: usize,
    fat: usize,
    heap: usize,
    root: u32,
}

impl Ex {
    fn new(d: &[u8]) -> Ex {
        let sec = 1usize << d[108];
        Ex { sec, cs: sec << d[109], fat: le32(d, 80) as usize * sec, heap: le32(d, 88) as usize * sec, root: le32(d, 96) }
    }

    fn at(&self, c: u32) -> usize {
        self.heap + (c as usize - 2) * self.cs
    }

    fn set(&self, d: &[u8], name: &str) -> usize {
        let base = self.at(self.root);
        let mut o = base;
        while o < base + self.cs {
            if d[o] == 0x85 {
                let n = d[o + 1] as usize + 1;
                let nl = d[o + 35] as usize;
                let units: Vec<u16> = (0..nl).map(|i| le16(d, o + 64 + (i / 15) * 32 + 2 + (i % 15) * 2) as u16).collect();
                if String::from_utf16_lossy(&units) == name {
                    return o;
                }
                o += n * 32;
            } else {
                o += 32;
            }
        }
        panic!("{name} not in root");
    }

    fn reseal(&self, d: &mut [u8], o: usize) {
        let n = d[o + 1] as usize + 1;
        let s = set_sum(&d[o..o + n * 32]);
        d[o + 2..o + 4].copy_from_slice(&s.to_le_bytes());
    }
}

pub fn dirty_flag(d: &mut [u8], exfat: bool, on: bool) {
    if exfat {
        if on {
            d[106] |= 2;
        } else {
            d[106] &= !2;
        }
        return;
    }
    let bps = le16(d, 11);
    let fat = le16(d, 14) * bps;
    let (size, o, bit) = match le16(d, 22) {
        0 => (le32(d, 36) as usize * bps, 7, 0x08),
        n => (n * bps, 3, 0x80),
    };
    for k in 0..d[16] as usize {
        let o = fat + k * size + o;
        if on {
            d[o] &= !bit;
        } else {
            d[o] |= bit;
        }
    }
}

fn dirty_set(d: &[u8], exfat: bool) -> bool {
    if exfat {
        return d[106] & 2 != 0;
    }
    let bps = le16(d, 11);
    let (o, bit) = if le16(d, 22) == 0 { (7, 0x08) } else { (3, 0x80) };
    d[le16(d, 14) * bps + o] & bit == 0
}

fn short(d: &[u8], n: &[u8; 11]) -> usize {
    (0..d.len()).step_by(32).find(|&o| &d[o..o + 11] == n).unwrap()
}

type Built = (Vec<u8>, Vec<u8>, Vec<u8>);

fn build(exfat: bool, path: &Path) -> Result<Built, String> {
    if exfat {
        img::newfs_exfat(path, 16, 4096, 1, "DIRTY")?;
    } else {
        img::newfs_fat(path, 16, 16, 512, None, "DIRTY")?;
    }
    let mut rng = Rng(11);
    let a = rng.bytes(30_000);
    let b = rng.bytes(9_000);
    let (mem, mut f) = mount_image(std::fs::read(path).unwrap(), 512, true)?;
    let root = f.root();
    let ia = f.create(root, "A.BIN", false).map_err(e)?;
    f.write(ia, 0, &a[..10_000]).map_err(e)?;
    let ib = f.create(root, "B.BIN", false).map_err(e)?;
    f.write(ib, 0, &b).map_err(e)?;
    f.write(ia, 10_000, &a[10_000..]).map_err(e)?;
    f.sync().map_err(e)?;
    drop(f);
    Ok((mem.data(), a, b))
}

fn first_of(d: &[u8], exfat: bool, name: &str) -> u32 {
    if exfat {
        let x = Ex::new(d);
        le32(d, x.set(d, name) + 52)
    } else {
        let mut n = [b' '; 11];
        let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
        n[..stem.len()].copy_from_slice(stem.as_bytes());
        n[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
        let o = short(d, &n);
        (le16(d, o + 20) as u32) << 16 | le16(d, o + 26) as u32
    }
}

fn point(d: &mut [u8], exfat: bool, name: &str, first: u32) {
    if exfat {
        let x = Ex::new(d);
        let o = x.set(d, name);
        put32(d, o + 52, first);
        d[o + 33] &= !2;
        x.reseal(d, o);
    } else {
        let mut n = [b' '; 11];
        let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
        n[..stem.len()].copy_from_slice(stem.as_bytes());
        n[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
        let o = short(d, &n);
        d[o + 26..o + 28].copy_from_slice(&(first as u16).to_le_bytes());
    }
}

fn break_chain(d: &mut [u8], exfat: bool, first: u32) {
    if exfat {
        let x = Ex::new(d);
        put32(d, x.fat + first as usize * 4, 1);
    } else {
        let bps = le16(d, 11);
        let fat = le16(d, 14) * bps;
        let size = le16(d, 22) * bps;
        for k in 0..d[16] as usize {
            let o = fat + k * size + first as usize * 2;
            d[o..o + 2].copy_from_slice(&0u16.to_le_bytes());
        }
    }
}

fn expect_problem(d: Vec<u8>, exfat: bool, want: &str, keep: &[(&str, &[u8])]) -> Result<String, String> {
    let (mem, mut f) = mount_image(d.clone(), 512, true)?;
    let (_, free0) = f.usage().map_err(e)?;
    let mut st = Stats::default();
    run_check(&mut *f, 100, &mut st)?;
    let h = f.health().unwrap_or_default();
    if !h.starts_with(want) {
        return Err(format!("health {h:?}, want {want:?}"));
    }
    if mem.data() != d {
        return Err("the check wrote to a damaged volume".into());
    }
    for (name, body) in keep {
        let ino = resolve(&mut *f, name).map_err(e)?;
        if read_all(&mut *f, ino, body.len() as u64).map_err(e)? != *body {
            return Err(format!("{name} changed"));
        }
    }
    let root = f.root();
    let c = f.create(root, "C.BIN", false).map_err(e)?;
    f.write(c, 0, &[5u8; 20_000]).map_err(e)?;
    f.sync().map_err(e)?;
    f.remove(root, "C.BIN").map_err(e)?;
    f.sync().map_err(e)?;
    let (_, free1) = f.usage().map_err(e)?;
    if free1 > free0 {
        return Err(format!("space was freed on a damaged volume: {free0} -> {free1}"));
    }
    drop(f);
    if !dirty_set(&mem.data(), exfat) {
        return Err("dirty flag was cleared on a damaged volume".into());
    }
    Ok(h)
}

pub fn dirty_suite(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "dirty");
    for exfat in [false, true] {
        let kind = if exfat { "exfat" } else { "fat16" };
        let path = dir.join(format!("{kind}.img"));
        let (base, a, b) = match build(exfat, &path) {
            Ok(x) => x,
            Err(m) => {
                rep.bad(&format!("{kind} dirty base"), &m);
                continue;
            }
        };
        if exfat {
            let x = Ex::new(&base);
            let flags = |n: &str| base[x.set(&base, n) + 33];
            let r = if flags("A.BIN") & 2 == 0 && flags("B.BIN") & 2 != 0 {
                std::fs::write(&path, &base).unwrap();
                img::fsck(&path, true).and_then(|_| {
                    let (_, mut f) = mount_image(base.clone(), 512, false)?;
                    for (name, body) in [("A.BIN", &a), ("B.BIN", &b)] {
                        let ino = resolve(&mut *f, name).map_err(e)?;
                        if read_all(&mut *f, ino, body.len() as u64).map_err(e)? != *body {
                            return Err(format!("{name} differs"));
                        }
                    }
                    Ok(())
                })
            } else {
                Err(format!("flags A {:#x} B {:#x}", flags("A.BIN"), flags("B.BIN")))
            };
            rep.check("exfat: a contiguous file that cannot grow in place switches to a FAT chain, its neighbour stays contiguous, fsck clean", r);
        }
        let fa = first_of(&base, exfat, "A.BIN");
        let mut d = base.clone();
        point(&mut d, exfat, "B.BIN", fa);
        dirty_flag(&mut d, exfat, true);
        let r = expect_problem(d, exfat, "cross-linked", &[("A.BIN", &a), ("B.BIN", &a[..b.len()])]);
        rep.check(&format!("{kind}: dirty volume with a cross-link: reported ({}), nothing written by the check, nothing freed, still writable, dirty flag kept", r.as_deref().unwrap_or("-")), r.map(|_| ()));
        let mut d = base.clone();
        break_chain(&mut d, exfat, fa);
        dirty_flag(&mut d, exfat, true);
        let r = expect_problem(d, exfat, "bad cluster chain", &[("B.BIN", &b)]);
        rep.check(&format!("{kind}: dirty volume with a broken chain: reported ({}), nothing freed, still writable", r.as_deref().unwrap_or("-")), r.map(|_| ()));
        let mut d = base.clone();
        let r = (|| -> Result<(), String> {
            let (mem, mut f) = mount_image(d.clone(), 512, true)?;
            let root = f.root();
            let x = f.create(root, "LOST.BIN", false).map_err(e)?;
            f.write(x, 0, &[9u8; 40_000]).map_err(e)?;
            f.sync().map_err(e)?;
            let (_, before) = f.usage().map_err(e)?;
            drop(f);
            d = mem.data();
            if exfat {
                let x = Ex::new(&d);
                let o = x.set(&d, "LOST.BIN");
                for k in 0..d[o + 1] as usize + 1 {
                    d[o + k * 32] &= 0x7F;
                }
            } else {
                let o = short(&d, b"LOST    BIN");
                d[o] = 0xE5;
            }
            dirty_flag(&mut d, exfat, true);
            let (mem, mut f) = mount_image(d, 512, true)?;
            if f.health().is_none() {
                return Err("dirty volume reported healthy".into());
            }
            let mut st = Stats::default();
            run_check(&mut *f, 100, &mut st)?;
            if let Some(h) = f.health() {
                return Err(format!("health after check {h:?}"));
            }
            let (_, after) = f.usage().map_err(e)?;
            if after < before + 40_000 {
                return Err(format!("lost chain not reclaimed: {before} -> {after}"));
            }
            for (name, body) in [("A.BIN", &a), ("B.BIN", &b)] {
                let ino = resolve(&mut *f, name).map_err(e)?;
                if read_all(&mut *f, ino, body.len() as u64).map_err(e)? != *body {
                    return Err(format!("{name} changed"));
                }
            }
            drop(f);
            let out = mem.data();
            if dirty_set(&out, exfat) {
                return Err("dirty flag still set after a clean check".into());
            }
            std::fs::write(&path, &out).unwrap();
            img::fsck(&path, exfat)
        })();
        rep.check(&format!("{kind}: dirty volume with a lost chain: check reclaims it, clears the dirty flag, fsck clean"), r);
    }
    refusals(&dir, rep);
}

fn refused(d: Vec<u8>, why: &str, names: &[&str]) -> Result<(), String> {
    let (mem, mut f) = mount_image(d.clone(), 512, true)?;
    let h = f.health().unwrap_or_default();
    if !h.contains(why) {
        return Err(format!("health {h:?}, want {why:?}"));
    }
    let root = f.root();
    let got: Vec<String> = f.list(root).map_err(e)?.into_iter().map(|(n, _)| n).collect();
    for n in names {
        if !got.iter().any(|g| g == n) {
            return Err(format!("{n} not listed"));
        }
    }
    if f.create(root, "NEW.TXT", false) != Err(Error::ReadOnly) {
        return Err("create allowed".into());
    }
    let ino = resolve(&mut *f, names[0]).map_err(e)?;
    if f.write(ino, 0, b"x") != Err(Error::ReadOnly) || f.truncate(ino, 0) != Err(Error::ReadOnly) || f.remove(root, names[0]) != Err(Error::ReadOnly) {
        return Err("write allowed".into());
    }
    let mut b = [0u8; 16];
    f.read(ino, 0, &mut b).map_err(e)?;
    f.sync().map_err(e)?;
    drop(f);
    if mem.data() != d {
        return Err("the image changed".into());
    }
    Ok(())
}

fn refusals(dir: &Path, rep: &mut Report) {
    let path = dir.join("texfat.img");
    let r = img::newfs_exfat(&path, 16, 4096, 2, "TEX").and_then(|_| {
        let d = std::fs::read(&path).unwrap();
        let (mem, mut f) = mount_image(d.clone(), 512, true)?;
        let root = f.root();
        if f.create(root, "X.TXT", false) != Err(Error::ReadOnly) {
            return Err("create allowed on TexFAT".into());
        }
        f.list(root).map_err(e)?;
        let h = f.health().unwrap_or_default();
        drop(f);
        if mem.data() != d {
            return Err("the image changed".into());
        }
        if h.contains("TexFAT") { Ok(()) } else { Err(format!("health {h:?}")) }
    });
    rep.check("exfat: TexFAT volume (two FATs) mounts read-only, says why", r);
    let path = dir.join("refuse.img");
    let (base, _, _) = match build(true, &path) {
        Ok(x) => x,
        Err(m) => {
            rep.bad("exfat refusal base", &m);
            return;
        }
    };
    let names = ["A.BIN", "B.BIN"];
    let mut d = base.clone();
    d[300] ^= 0x55;
    rep.check("exfat: bad main boot checksum: backup used, read-only, reads work, image untouched", refused(d, "boot sector checksum", &names));
    let mut d = base.clone();
    d[106] |= 0x10;
    rep.check("exfat: unknown volume flag: read-only, reads work, image untouched", refused(d, "unknown volume flags", &names));
    let mut d = base.clone();
    d[106] |= 0x01;
    rep.check("exfat: second FAT active: read-only, image untouched", refused(d, "unknown volume flags", &names));
    let mut d = base.clone();
    d[105] = 2;
    let sec = 1usize << d[108];
    let sum = d[..11 * sec].iter().enumerate().filter(|&(i, _)| i != 106 && i != 107 && i != 112).fold(0u32, |s, (_, &x)| s.rotate_right(1).wrapping_add(x as u32));
    for k in 0..sec / 4 {
        put32(&mut d, 11 * sec + k * 4, sum);
    }
    rep.check("exfat: unknown version: read-only, image untouched", refused(d, "version", &names));
    let mut d = base.clone();
    let x = Ex::new(&d);
    let up = {
        let o = x.at(x.root);
        (0..x.cs / 32).map(|i| o + i * 32).find(|&p| d[p] == 0x82).unwrap()
    };
    let at = x.at(le32(&d, up + 20)) + 40;
    d[at] ^= 1;
    rep.check("exfat: up-case table checksum wrong: read-only, image untouched", refused(d, "up-case", &names));
    let mut d = base.clone();
    let o = x.set(&d, "B.BIN");
    d[o + 2] ^= 1;
    let r = (|| -> Result<(), String> {
        let (mem, mut f) = mount_image(d.clone(), 512, true)?;
        let root = f.root();
        if resolve(&mut *f, "B.BIN").is_ok() {
            return Err("damaged set listed".into());
        }
        if f.create(root, "NEW.TXT", false) != Err(Error::ReadOnly) {
            return Err("create allowed in a folder with a damaged entry".into());
        }
        let a = resolve(&mut *f, "A.BIN").map_err(e)?;
        let mut b = [0u8; 8];
        f.read(a, 0, &mut b).map_err(e)?;
        drop(f);
        if mem.data() != d { Err("image changed".into()) } else { Ok(()) }
    })();
    rep.check("exfat: entry set checksum wrong on a clean volume: entry hidden, folder read-only, image untouched", r);
}
