use std::path::{Path, PathBuf};

use crate::util::sh;

pub fn newfs_fat(path: &Path, bits: u32, mb: u64, sec: u32, spc: Option<u32>, label: &str) -> Result<(), String> {
    let _ = std::fs::remove_file(path);
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    f.set_len(mb << 20).map_err(|e| e.to_string())?;
    drop(f);
    let sectors = ((mb << 20) / sec as u64).to_string();
    let (bits, sec) = (bits.to_string(), sec.to_string());
    let spc = spc.map(|c| c.to_string());
    let mut args = vec!["-F", &bits, "-S", &sec, "-s", &sectors, "-v", label];
    if let Some(c) = &spc {
        args.extend(["-c", c]);
    }
    let p = path.to_str().unwrap();
    args.push(p);
    let (ok, out) = sh("newfs_msdos", &args);
    if !ok {
        return Err(format!("newfs_msdos {args:?}: {out}"));
    }
    Ok(())
}

pub fn hdi(path: &Path, fs: &str, layout: &str, mb: u64, label: &str) -> Result<(), String> {
    let dmg = path.with_extension("dmg");
    let cdr = path.with_extension("cdr");
    let _ = std::fs::remove_file(&dmg);
    let _ = std::fs::remove_file(&cdr);
    let _ = std::fs::remove_file(path);
    let size = format!("{mb}m");
    let (ok, out) = sh("hdiutil", &["create", "-size", &size, "-fs", fs, "-layout", layout, "-volname", label, "-o", dmg.to_str().unwrap()]);
    if !ok {
        return Err(format!("hdiutil create: {out}"));
    }
    let stem = path.with_extension("");
    let (ok, out) = sh("hdiutil", &["convert", dmg.to_str().unwrap(), "-format", "UDTO", "-o", stem.to_str().unwrap()]);
    let _ = std::fs::remove_file(&dmg);
    if !ok {
        return Err(format!("hdiutil convert: {out}"));
    }
    std::fs::rename(&cdr, path).map_err(|e| e.to_string())
}

pub struct Attached {
    pub dev: String,
    pub mp: PathBuf,
}

impl Attached {
    pub fn new(img: &Path, mp: &Path, ro: bool) -> Result<Self, String> {
        std::fs::create_dir_all(mp).map_err(|e| e.to_string())?;
        let mut args = vec!["attach", "-imagekey", "diskimage-class=CRawDiskImage", "-nobrowse", "-noverify", "-mountpoint", mp.to_str().unwrap()];
        if ro {
            args.push("-readonly");
        }
        args.push(img.to_str().unwrap());
        let (ok, out) = sh("hdiutil", &args);
        let dev = out.lines().filter_map(|l| l.split_whitespace().next()).filter(|d| d.starts_with("/dev/disk")).min_by_key(|d| d.len()).map(String::from);
        match (ok, dev) {
            (true, Some(dev)) => Ok(Attached { dev, mp: mp.to_path_buf() }),
            (_, Some(dev)) => {
                sh("hdiutil", &["detach", &dev, "-force"]);
                Err(format!("hdiutil attach: {out}"))
            }
            _ => Err(format!("hdiutil attach: {out}")),
        }
    }
}

fn owned(img: &Path, dev: &str) -> bool {
    let want = std::fs::canonicalize(img).unwrap_or_else(|_| img.to_path_buf());
    for _ in 0..10 {
        let (_, out) = sh("hdiutil", &["info"]);
        let mine = out.split("================================================").any(|sec| {
            let path = sec.lines().find_map(|l| l.strip_prefix("image-path").map(|r| r.trim_start_matches([' ', '\t', ':']).trim().to_string()));
            path.is_some_and(|p| std::fs::canonicalize(&p).map(|c| c == want).unwrap_or(false)) && sec.lines().any(|l| l.split_whitespace().next() == Some(dev))
        });
        if mine {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    false
}

impl Attached {
    pub fn raw(img: &Path) -> Result<Self, String> {
        let (ok, out) = sh("hdiutil", &["attach", "-imagekey", "diskimage-class=CRawDiskImage", "-nomount", "-noverify", img.to_str().unwrap()]);
        let dev = out.lines().filter_map(|l| l.split_whitespace().next()).filter(|d| d.starts_with("/dev/disk")).min_by_key(|d| d.len()).map(String::from);
        match (ok, dev) {
            (true, Some(dev)) if owned(img, &dev) => Ok(Attached { dev, mp: PathBuf::new() }),
            (_, Some(dev)) => {
                if owned(img, &dev) {
                    sh("hdiutil", &["detach", &dev, "-force"]);
                }
                Err(format!("hdiutil attach: {out}"))
            }
            _ => Err(format!("hdiutil attach: {out}")),
        }
    }
}

pub fn newfs_exfat(path: &Path, mb: u64, cs: u32, fats: u32, label: &str) -> Result<(), String> {
    let _ = std::fs::remove_file(path);
    let f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    f.set_len(mb << 20).map_err(|e| e.to_string())?;
    drop(f);
    let a = Attached::raw(path)?;
    let (cs, fats) = (cs.to_string(), fats.to_string());
    let (ok, out) = sh("newfs_exfat", &["-R", "-b", &cs, "-n", &fats, "-v", label, &a.dev]);
    drop(a);
    if ok { Ok(()) } else { Err(format!("newfs_exfat: {out}")) }
}

impl Drop for Attached {
    fn drop(&mut self) {
        for _ in 0..5 {
            if sh("hdiutil", &["detach", &self.dev]).0 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        sh("hdiutil", &["detach", &self.dev, "-force"]);
    }
}

pub fn fsck(img: &Path, exfat: bool) -> Result<(), String> {
    let (ok, out) = if exfat {
        let a = Attached::raw(img)?;
        sh("fsck_exfat", &["-n", &a.dev])
    } else {
        sh("fsck_msdos", &["-n", img.to_str().unwrap()])
    };
    if ok && !out.contains('?') {
        Ok(())
    } else {
        Err(out.lines().filter(|l| !l.starts_with("** ")).collect::<Vec<_>>().join(" | "))
    }
}

pub fn populate(img: &Path, mp: &Path, src: &Path) -> Result<(), String> {
    let a = Attached::new(img, mp, false)?;
    let from = format!("{}/.", src.display());
    let (ok, out) = sh("cp", &["-RX", &from, a.mp.to_str().unwrap()]);
    for junk in [".fseventsd", ".Spotlight-V100", ".Trashes", ".TemporaryItems"] {
        let _ = std::fs::remove_dir_all(a.mp.join(junk));
    }
    drop(a);
    if ok { Ok(()) } else { Err(format!("cp: {out}")) }
}

pub fn tz_offset(_epoch: u64) -> i64 {
    let (_, out) = sh("date", &["+%z"]);
    let s = out.trim();
    if s.len() != 5 {
        return 0;
    }
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let h: i64 = s[1..3].parse().unwrap_or(0);
    let m: i64 = s[3..5].parse().unwrap_or(0);
    sign * (h * 3600 + m * 60)
}
