use std::path::Path;

use crate::block::Mem;
use crate::fs::bfs::{self, Bfs, Dev};
use crate::fs::{self, Error, FileSystem, part};
use crate::suites::Report;
use crate::util::{Rng, read_all, scratch};

const PAGE: usize = 4096;
const SIZE: usize = 3 << 20;
const PIECE: usize = 32 << 10;

fn e(x: Error) -> String {
    format!("{x:?}")
}

fn raw(mem: &Mem, ext: &[(u64, u64)]) -> Vec<u8> {
    let s = mem.0.lock().unwrap();
    let bs = s.bs as u64;
    let mut out = Vec::new();
    for &(lba, n) in ext {
        out.extend_from_slice(&s.data[(lba * bs) as usize..((lba + n) * bs) as usize]);
    }
    out
}

fn poke(mem: &Mem, ext: &[(u64, u64)], at: usize, bytes: &[u8]) {
    let mut s = mem.0.lock().unwrap();
    let bs = s.bs;
    let mut skip = at;
    for &(lba, n) in ext {
        let len = n as usize * bs;
        if skip < len {
            let start = lba as usize * bs + skip;
            s.data[start..start + bytes.len()].copy_from_slice(bytes);
            return;
        }
        skip -= len;
    }
    panic!("offset {at} is past the extents");
}

fn open_any(mem: &Mem) -> Result<Box<dyn FileSystem>, String> {
    let h = mem.handle();
    let p = part::scan(&h).first().cloned().ok_or("no partition")?;
    fs::mount_any(h, p.start, p.blocks, false).map_err(|x| format!("mount: {x:?}"))
}

fn fragmented(f: &mut dyn FileSystem, rng: &mut Rng) -> Result<(u64, Vec<u8>), String> {
    let root = f.root();
    let filler = f.create(root, "filler.bin", false).map_err(e)?;
    let ino = f.create(root, "swapfile", false).map_err(e)?;
    let want = rng.bytes(SIZE);
    for (i, piece) in want.chunks(PIECE).enumerate() {
        f.write(ino, (i * PIECE) as u64, piece).map_err(e)?;
        f.write(filler, (i * PIECE) as u64, &rng.bytes(PIECE)).map_err(e)?;
    }
    f.sync().map_err(e)?;
    Ok((ino, want))
}

fn mapped(mem: &Mem, f: &mut dyn FileSystem, ino: u64, want: &[u8]) -> Result<Vec<(u64, u64)>, String> {
    let ext = f.extents(ino).map_err(e)?;
    let got = raw(mem, &ext);
    if got.len() < want.len() || got[..want.len()] != *want {
        return Err(format!("the {} extents do not hold the file's bytes", ext.len()));
    }
    if ext.len() < 4 {
        return Err(format!("the file is in {} pieces, want a fragmented one", ext.len()));
    }
    Ok(ext)
}

fn swapped(mem: &Mem, ext: &[(u64, u64)], want: &mut [u8], rng: &mut Rng) {
    for page in [1usize, 37, 300, SIZE / PAGE - 1] {
        let fresh = rng.bytes(PAGE);
        poke(mem, ext, page * PAGE, &fresh);
        want[page * PAGE..(page + 1) * PAGE].copy_from_slice(&fresh);
    }
}

fn reread(f: &mut dyn FileSystem, want: &[u8]) -> Result<(), String> {
    let root = f.root();
    let ino = f.lookup(root, "swapfile").map_err(e)?;
    let got = read_all(f, ino, want.len() as u64).map_err(e)?;
    if got != want {
        return Err(String::from("the file does not read back the pages written to its blocks"));
    }
    Ok(())
}

fn on_image(rep: &mut Report, what: &str, path: &Path, open: impl Fn(&Mem) -> Result<Box<dyn FileSystem>, String>, after: impl Fn(&Path) -> Result<(), String>) {
    let r = (|| -> Result<(), String> {
        let mem = Mem::new(std::fs::read(path).map_err(|x| x.to_string())?, 512);
        let mut rng = Rng(0x5357_4150);
        let mut f = open(&mem)?;
        let (ino, mut want) = fragmented(&mut *f, &mut rng)?;
        let ext = mapped(&mem, &mut *f, ino, &want)?;
        drop(f);
        swapped(&mem, &ext, &mut want, &mut rng);
        let mut f = open(&mem)?;
        reread(&mut *f, &want)?;
        drop(f);
        std::fs::write(path, mem.data()).map_err(|x| x.to_string())?;
        after(path)
    })();
    rep.check(what, r);
}

fn ext4_holes(rep: &mut Report, dir: &Path) {
    let what = "ext4: a file with a hole is refused as swap";
    let path = dir.join("holes.img");
    let r = (|| -> Result<(), String> {
        crate::ext4test::mkfs(&path, 32, &["-t", "ext4", "-b", "4096"], None)?;
        let mem = Mem::new(std::fs::read(&path).map_err(|x| x.to_string())?, 512);
        let mut f = crate::ext4test::open_dev(mem.handle(), true)?;
        let root = f.root();
        let ino = f.create(root, "holes", false).map_err(e)?;
        f.write(ino, 0, &[1u8; PAGE]).map_err(e)?;
        f.write(ino, 1 << 20, &[2u8; PAGE]).map_err(e)?;
        f.sync().map_err(e)?;
        match f.extents(ino) {
            Err(Error::Unsupported) => Ok(()),
            other => Err(format!("extents gave {other:?}")),
        }
    })();
    rep.check(what, r);
}

fn on_bfs(rep: &mut Report) {
    let what = "bramblefs: a fragmented swap file maps to its blocks, reads back after raw page writes, check clean, mode unchanged";
    let r = (|| -> Result<(), String> {
        let mem = Mem::new(vec![0u8; 48 << 20], 512);
        let blocks = (48 << 20) / 512;
        let dev = Dev::new(mem.handle(), &[(0, blocks)]).map_err(e)?;
        bfs::format(&dev, "store").map_err(e)?;
        let mut rng = Rng(0x4246_5357);
        let mut f = Bfs::open(dev.clone(), false).map_err(e)?;
        let (ino, mut want) = fragmented(&mut f, &mut rng)?;
        f.set_mode(ino, 0o600).map_err(e)?;
        let ext = mapped(&mem, &mut f, ino, &want)?;
        f.sync().map_err(e)?;
        drop(f);
        swapped(&mem, &ext, &mut want, &mut rng);
        let mut f = Bfs::open(Dev::new(mem.handle(), &[(0, blocks)]).map_err(e)?, false).map_err(e)?;
        reread(&mut f, &want)?;
        let mode = f.meta(ino).map_err(e)?.posix.unwrap_or_default().mode;
        if mode & 0o7777 != 0o600 || mode & !0o177777 != 0 {
            return Err(format!("the mode reads as {mode:o}"));
        }
        f.set_mode(ino, 0o640).map_err(e)?;
        f.sync().map_err(e)?;
        drop(f);
        let mut f = Bfs::open(Dev::new(mem.handle(), &[(0, blocks)]).map_err(e)?, false).map_err(e)?;
        reread(&mut f, &want)?;
        f.check().map(|_| ())
    })();
    rep.check(what, r);
}

pub fn suite(work: &Path, rep: &mut Report) {
    let dir = scratch(work, "swap");
    let fat = dir.join("fat32.img");
    match crate::img::newfs_fat(&fat, 32, 300, 512, Some(8), "SWAP") {
        Ok(()) => on_image(rep, "fat32: a fragmented swap file maps to its blocks, reads back after raw page writes, fsck_msdos clean", &fat, open_any, |p| crate::img::fsck(p, false)),
        Err(x) => rep.bad("fat32 swap file", &x),
    }
    let exfat = dir.join("exfat.img");
    match crate::img::hdi(&exfat, "ExFAT", "MBRSPUD", 64, "SWAP") {
        Ok(()) => on_image(rep, "exfat: a fragmented swap file maps to its blocks and reads back after raw page writes", &exfat, open_any, |_| Ok(())),
        Err(x) => rep.bad("exfat swap file", &x),
    }
    if crate::ext4test::available() {
        let ext4 = dir.join("ext4.img");
        match crate::ext4test::mkfs(&ext4, 64, &["-t", "ext4", "-b", "4096"], None) {
            Ok(()) => on_image(rep, "ext4: a fragmented swap file maps to its blocks, reads back after raw page writes, e2fsck clean", &ext4, |m| crate::ext4test::open_dev(m.handle(), true), crate::ext4test::clean),
            Err(x) => rep.bad("ext4 swap file", &x),
        }
        ext4_holes(rep, &dir);
    } else {
        println!("  skip ext4 swap files: e2fsprogs not found (brew install e2fsprogs)");
    }
    on_bfs(rep);
    let _ = std::fs::remove_dir_all(&dir);
}
