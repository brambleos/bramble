use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::fs::{Error, FileSystem, Ino};

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }

    pub fn bytes(&mut self, n: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(n + 8);
        while v.len() < n {
            v.extend_from_slice(&self.next().to_le_bytes());
        }
        v.truncate(n);
        v
    }

    pub fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len() as u64) as usize]
    }
}

pub fn sh(cmd: &str, args: &[&str]) -> (bool, String) {
    match Command::new(cmd).args(args).output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), s)
        }
        Err(e) => (false, format!("{cmd}: {e}")),
    }
}

pub fn have(cmd: &str) -> bool {
    Command::new("sh").args(["-c", &format!("command -v {cmd}")]).output().is_ok_and(|o| o.status.success())
}

#[derive(Clone, PartialEq, Debug)]
pub enum Item {
    Dir,
    File(Vec<u8>),
}

pub type Tree = BTreeMap<String, Item>;

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

pub fn fs_tree(fs: &mut dyn FileSystem) -> Result<Tree, Error> {
    let mut t = Tree::new();
    let mut stack = vec![(fs.root(), String::new())];
    while let Some((ino, path)) = stack.pop() {
        for (name, child) in fs.list(ino)? {
            let p = join(&path, &name);
            let m = fs.meta(child)?;
            if m.dir {
                t.insert(p.clone(), Item::Dir);
                stack.push((child, p));
            } else {
                t.insert(p, Item::File(read_all(fs, child, m.size)?));
            }
        }
    }
    Ok(t)
}

pub fn read_all(fs: &mut dyn FileSystem, ino: Ino, size: u64) -> Result<Vec<u8>, Error> {
    let mut v = vec![0u8; size as usize];
    let mut off = 0;
    while off < v.len() {
        let n = fs.read(ino, off as u64, &mut v[off..])?;
        if n == 0 {
            return Err(Error::Io);
        }
        off += n;
    }
    Ok(v)
}

pub fn hidden(name: &str) -> bool {
    matches!(name, ".fseventsd" | ".Spotlight-V100" | ".Trashes" | ".TemporaryItems" | ".DS_Store") || name.starts_with("._")
}

pub fn host_tree(root: &Path) -> std::io::Result<Tree> {
    let mut t = Tree::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, path)) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if path.is_empty() && hidden(&name) || name.starts_with("._") {
                continue;
            }
            let p = join(&path, &name);
            if e.file_type()?.is_dir() {
                t.insert(p.clone(), Item::Dir);
                stack.push((e.path(), p));
            } else {
                t.insert(p, Item::File(std::fs::read(e.path())?));
            }
        }
    }
    Ok(t)
}

pub fn diff(want: &Tree, got: &Tree) -> Result<(), String> {
    let mut out = Vec::new();
    for (k, v) in want {
        match got.get(k) {
            None => out.push(format!("missing {k:?}")),
            Some(g) if g != v => out.push(format!("differs {k:?} ({} vs {})", desc(v), desc(g))),
            _ => {}
        }
    }
    for k in got.keys() {
        if !want.contains_key(k) {
            out.push(format!("extra {k:?}"));
        }
    }
    if out.is_empty() {
        Ok(())
    } else {
        let n = out.len();
        out.truncate(8);
        Err(format!("{n} differences: {}", out.join("; ")))
    }
}

fn desc(i: &Item) -> String {
    match i {
        Item::Dir => "dir".into(),
        Item::File(d) => format!("{} bytes", d.len()),
    }
}

pub fn resolve(fs: &mut dyn FileSystem, path: &str) -> Result<Ino, Error> {
    let mut ino = fs.root();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        ino = fs.lookup(ino, part)?;
    }
    Ok(ino)
}

pub fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

pub fn write_tree(root: &Path, t: &Tree) {
    for (p, v) in t {
        let full = root.join(p);
        match v {
            Item::Dir => std::fs::create_dir_all(&full).unwrap(),
            Item::File(d) => {
                std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                std::fs::write(&full, d).unwrap();
            }
        }
    }
}

pub fn scratch(base: &Path, name: &str) -> PathBuf {
    let p = base.join(name);
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

pub fn host_check(root: &Path, want: &Tree) -> Result<(), String> {
    let mut kids: BTreeMap<String, usize> = BTreeMap::new();
    kids.insert(String::new(), 0);
    for (k, v) in want {
        let name = k.rsplit('/').next().unwrap_or("");
        let dir = split(k).0.to_string();
        // Mirror the macOS-side filter below: junk names (AppleDouble `._`
        // shadows the driver leaves on FAT volumes, .DS_Store, ...) are
        // neither counted nor checked, on either side.
        if name.starts_with("._") || (dir.is_empty() && hidden(name)) {
            continue;
        }
        *kids.entry(dir).or_default() += 1;
        if matches!(v, Item::Dir) {
            kids.entry(k.clone()).or_default();
        }
        let full = root.join(k);
        let m = std::fs::metadata(&full).map_err(|e| format!("{k:?}: {e}"))?;
        match v {
            Item::Dir if !m.is_dir() => return Err(format!("{k:?} is not a directory")),
            Item::File(d) => {
                let got = std::fs::read(&full).map_err(|e| format!("{k:?}: {e}"))?;
                if &got != d {
                    return Err(format!("{k:?}: content differs ({} vs {} bytes)", got.len(), d.len()));
                }
            }
            _ => {}
        }
    }
    for (d, n) in kids {
        let mut count = 0;
        for e in std::fs::read_dir(root.join(&d)).map_err(|e| format!("{d:?}: {e}"))? {
            let name = e.map_err(|e| e.to_string())?.file_name().to_string_lossy().into_owned();
            if !(d.is_empty() && hidden(&name)) && !name.starts_with("._") {
                count += 1;
            }
        }
        if count != n {
            return Err(format!("{d:?}: macOS lists {count} entries, want {n}"));
        }
    }
    Ok(())
}
