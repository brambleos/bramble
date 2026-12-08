use std::collections::BTreeMap;

use crate::fs::{Error, FileSystem, Ino};
use crate::util::{Item, Rng, Tree, resolve, split};

pub struct Ctx {
    pub fs: Box<dyn FileSystem>,
    pub model: Tree,
    pub rng: Rng,
    pub mtimes: BTreeMap<String, u64>,
    pub bits: u32,
}

pub type R = Result<(), String>;

pub fn want<T: std::fmt::Debug>(what: &str, r: Result<T, Error>, e: Error) -> R {
    match r {
        Err(x) if x == e => Ok(()),
        other => Err(format!("{what}: expected {e:?}, got {other:?}")),
    }
}

pub fn ok<T>(what: &str, r: Result<T, Error>) -> Result<T, String> {
    r.map_err(|e| format!("{what}: {e:?}"))
}

impl Ctx {
    pub fn sync(&mut self) -> R {
        ok("sync", self.fs.sync())
    }

    pub fn ino(&mut self, path: &str) -> Result<Ino, Error> {
        resolve(&mut *self.fs, path)
    }

    pub fn free(&mut self) -> u64 {
        self.fs.usage().map(|u| u.1).unwrap_or(0)
    }

    pub fn mkdir(&mut self, path: &str) -> R {
        let (d, n) = split(path);
        let dir = ok(d, self.ino(d))?;
        ok(path, self.fs.create(dir, n, true))?;
        self.sync()?;
        self.model.insert(path.into(), Item::Dir);
        Ok(())
    }

    pub fn create(&mut self, path: &str) -> R {
        let (d, n) = split(path);
        let dir = ok(d, self.ino(d))?;
        ok(path, self.fs.create(dir, n, false))?;
        self.sync()?;
        self.model.insert(path.into(), Item::File(Vec::new()));
        Ok(())
    }

    pub fn put(&mut self, path: &str, data: &[u8], chunk: usize) -> R {
        self.create(path)?;
        let mut off = 0;
        while off < data.len() {
            let n = chunk.min(data.len() - off);
            self.write(path, off as u64, &data[off..off + n])?;
            off += n;
        }
        Ok(())
    }

    pub fn write(&mut self, path: &str, off: u64, data: &[u8]) -> R {
        let ino = ok(path, self.ino(path))?;
        let mut done = 0;
        while done < data.len() {
            let n = ok(path, self.fs.write(ino, off + done as u64, &data[done..]))?;
            if n == 0 {
                return Err(format!("{path}: zero write"));
            }
            self.sync()?;
            done += n;
        }
        let Some(Item::File(v)) = self.model.get_mut(path) else { return Err(format!("{path}: not in model")) };
        let end = off as usize + data.len();
        if v.len() < end {
            v.resize(end, 0);
        }
        v[off as usize..end].copy_from_slice(data);
        Ok(())
    }

    pub fn trunc(&mut self, path: &str, size: u64) -> R {
        let ino = ok(path, self.ino(path))?;
        ok(path, self.fs.truncate(ino, size))?;
        self.sync()?;
        let Some(Item::File(v)) = self.model.get_mut(path) else { return Err(format!("{path}: not in model")) };
        v.resize(size as usize, 0);
        Ok(())
    }

    pub fn rename(&mut self, from: &str, to: &str) -> R {
        let (fd, fname) = split(from);
        let (td, tname) = split(to);
        let a = ok(fd, self.ino(fd))?;
        let b = ok(td, self.ino(td))?;
        ok(&format!("rename {from} {to}"), self.fs.rename(a, fname, b, tname))?;
        self.sync()?;
        let keys: Vec<String> = self.model.keys().filter(|k| *k == from || k.starts_with(&format!("{from}/"))).cloned().collect();
        for k in keys {
            let v = self.model.remove(&k).unwrap();
            self.model.insert(format!("{to}{}", &k[from.len()..]), v);
        }
        if let Some(t) = self.mtimes.remove(from) {
            self.mtimes.insert(to.into(), t);
        }
        Ok(())
    }

    pub fn remove(&mut self, path: &str) -> R {
        let (d, n) = split(path);
        let dir = ok(d, self.ino(d))?;
        ok(&format!("remove {path}"), self.fs.remove(dir, n))?;
        self.sync()?;
        self.model.remove(path);
        self.mtimes.remove(path);
        Ok(())
    }

    pub fn check(&mut self, path: &str) -> R {
        let ino = ok(path, self.ino(path))?;
        let m = ok(path, self.fs.meta(ino))?;
        match self.model.get(path) {
            Some(Item::File(v)) => {
                let v = v.clone();
                let got = ok(path, crate::util::read_all(&mut *self.fs, ino, m.size))?;
                if got != v {
                    return Err(format!("{path}: content differs ({} vs {})", got.len(), v.len()));
                }
                Ok(())
            }
            Some(Item::Dir) if m.dir => Ok(()),
            _ => Err(format!("{path}: model mismatch")),
        }
    }

    pub fn files(&self) -> Vec<String> {
        self.model.iter().filter(|(_, v)| matches!(v, Item::File(_))).map(|(k, _)| k.clone()).collect()
    }

    pub fn dirs(&self) -> Vec<String> {
        self.model.iter().filter(|(_, v)| matches!(v, Item::Dir)).map(|(k, _)| k.clone()).collect()
    }
}
