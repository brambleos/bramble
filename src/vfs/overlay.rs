use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

use super::{Error, Id, Kind, VOL_SHIFT, Vfs, vol_of};
use crate::fs::Ino;
use crate::ramfs;
use crate::sync::SpinLock;

struct Layer {
    vol: usize,
    dirs: BTreeMap<usize, Ino>,
}

static LAYERS: SpinLock<Vec<Layer>> = SpinLock::new(Vec::new());

pub(super) fn below(dir: usize) -> Option<(usize, Ino)> {
    LAYERS.lock().iter().find_map(|l| l.dirs.get(&dir).map(|&ino| (l.vol, ino)))
}

fn under(dir: usize) -> Vec<(usize, Ino)> {
    LAYERS.lock().iter().filter_map(|l| l.dirs.get(&dir).map(|&ino| (l.vol, ino))).collect()
}

pub(super) fn forget(vol: usize) {
    LAYERS.lock().retain(|l| l.vol != vol);
}

fn is_lower(vol: usize) -> bool {
    LAYERS.lock().iter().any(|l| l.vol == vol)
}

impl Vfs {
    pub(super) fn lay(&self, top: usize, vol: usize) -> usize {
        self.lay_at(top, vol, false)
    }

    pub(super) fn lay_over(&self, top: usize, vol: usize) -> usize {
        self.lay_at(top, vol, true)
    }

    fn lay_at(&self, top: usize, vol: usize, over: bool) -> usize {
        let root = vol << VOL_SHIFT;
        let mut dirs = BTreeMap::new();
        let mut todo = Vec::new();
        if let Ok(ino) = self.on(root, |m| Ok(m.fs.root())) {
            todo.push((top, ino));
        }
        while let Some((up, ino)) = todo.pop() {
            dirs.insert(up, ino);
            let kids: Vec<(String, Ino)> = self
                .on(root, |m| {
                    let list = m.fs.list(ino)?;
                    Ok(list.into_iter().filter(|(_, k)| m.fs.meta(*k).is_ok_and(|meta| meta.dir)).collect())
                })
                .unwrap_or_default();
            for (name, k) in kids {
                let made = ramfs::with(|r| match r.lookup(up, &name) {
                    Ok(id) if r.node(id).is_some_and(ramfs::Node::is_dir) => Ok(id),
                    Ok(_) => Err(Error::Exists),
                    Err(_) => r.create(up, &name, true, 0, 0),
                });
                if let Some(Ok(id)) = made {
                    todo.push((id, k));
                }
            }
        }
        let n = dirs.len();
        let mut layers = LAYERS.lock();
        layers.retain(|l| l.vol != vol);
        if over {
            layers.insert(0, Layer { vol, dirs });
        } else {
            layers.push(Layer { vol, dirs });
        }
        n
    }

    pub fn lower(&self, id: Id) -> bool {
        vol_of(id) != 0 && is_lower(vol_of(id))
    }

    pub(super) fn fixed(&self, id: Id) -> bool {
        below(id).is_some() || self.lower(id)
    }

    pub(super) fn lookup_below(&self, dir: Id, name: &str) -> Result<Id, Error> {
        for (vol, ino) in under(dir) {
            let found = self.on(vol << VOL_SHIFT, |m| {
                let found = m.fs.lookup(ino, name)?;
                Ok(m.register(found, dir, name))
            });
            if found.is_ok() {
                return found;
            }
        }
        Err(Error::NotFound)
    }

    pub(super) fn merge_below(&self, dir: Id, out: &mut Vec<Id>) {
        let layers = under(dir);
        if layers.is_empty() {
            return;
        }
        let mut seen: BTreeSet<String> = ramfs::with(|r| r.children(dir).map(|k| k.iter().filter_map(|&c| r.node(c).map(|n| n.name.clone())).collect())).and_then(Result::ok).unwrap_or_default();
        for (vol, ino) in layers {
            let extra = self.on(vol << VOL_SHIFT, |m| {
                let list = m.fs.list(ino)?;
                Ok(list.into_iter().filter(|(n, _)| !seen.contains(n)).map(|(name, k)| (m.register(k, dir, &name), name)).collect::<Vec<(Id, String)>>())
            });
            for (id, name) in extra.unwrap_or_default() {
                seen.insert(name);
                out.push(id);
            }
        }
    }

    pub(super) fn free_below(&self, dir: Id, name: &str) -> Result<(), Error> {
        for (vol, ino) in under(dir) {
            if self.on(vol << VOL_SHIFT, |m| m.fs.lookup(ino, name)).is_ok() {
                return Err(Error::Exists);
            }
        }
        Ok(())
    }

    pub fn raise(&self, id: Id, keep: bool) -> Result<Id, Error> {
        if !self.lower(id) {
            return Ok(id);
        }
        let n = self.node(id).ok_or(Error::NotFound)?;
        if n.kind != Kind::File || vol_of(n.parent) != 0 {
            return Err(Error::ReadOnly);
        }
        let data = if keep { self.read(id)? } else { Vec::new() };
        ramfs::with(|r| {
            let up = r.create(n.parent, &n.name, false, n.uid, n.gid)?;
            let done = r.write(up, &data, false).and_then(|()| r.set_mode(up, n.mode | 0o200));
            if let Err(e) = done {
                let _ = r.remove(up, false);
                return Err(e);
            }
            Ok(up)
        })
        .unwrap_or(Err(Error::NotFound))
    }
}
