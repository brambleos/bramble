use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::Ordering;

use super::{Error, GENERATION, HELD, Id, ROOT, Vfs, overlay, vol_of};
use crate::fs::pkgimg::{Image, Span};
use crate::sync::SpinLock;
use crate::{block, notify, ramfs};

const AT: &str = "/usr";

struct Pkg {
    name: String,
    vol: usize,
    files: usize,
    bytes: u64,
    span: Span,
    retired: Option<Option<String>>,
}

static PKGS: SpinLock<Vec<Pkg>> = SpinLock::new(Vec::new());

pub(super) fn forget(vol: usize) {
    PKGS.lock().retain(|p| p.vol != vol);
}

pub(super) fn retired(vol: usize) -> bool {
    PKGS.lock().iter().any(|p| p.vol == vol && p.retired.is_some())
}

pub(super) fn active(vol: usize) -> bool {
    PKGS.lock().iter().any(|p| p.vol == vol && p.retired.is_none())
}

fn in_use(vol: usize) -> bool {
    HELD.lock().keys().any(|&id| vol_of(id) == vol)
}

impl Vfs {
    pub fn card_span(&self, path: &str) -> Result<(Span, u64), Error> {
        let id = self.resolve(ROOT, path)?;
        let n = self.node(id).ok_or(Error::NotFound)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        if vol_of(id) == 0 {
            return Err(Error::Unsupported);
        }
        let (dev, ext) = self.on(id, |m| {
            m.sync_now()?;
            let ino = self.ino(m, id)?;
            Ok((m.block, m.fs.extents(ino)?))
        })?;
        let dev = block::open(dev).ok_or(Error::Gone)?;
        Ok((Span::new(dev, &ext, 0, n.len)?, n.mtime))
    }

    pub fn add_layer(&self, name: &str, span: Span, entries: &[(&str, u16, Range<usize>)], mtime: u64, gone: Option<String>) -> Result<usize, Error> {
        let info = span.device().clone();
        let bytes = span.len();
        let kept = span.clone();
        let img = Image::new(span, entries, mtime, name)?;
        let files = img.files();
        let point = ramfs::with(|r| r.mkdir_all(AT, 0, 0)).ok_or(Error::Busy)??;
        self.add_mount(Box::new(img), point, String::from(name), &info, true, Some((0, 0)), true);
        let vol = {
            let mut mounts = self.mounts.borrow_mut();
            let m = mounts.last_mut().ok_or(Error::NotFound)?;
            m.exec = true;
            m.union = true;
            m.vol
        };
        self.lay_over(point, vol);
        let old = {
            let mut pkgs = PKGS.lock();
            let old: Vec<usize> = pkgs.iter().filter(|p| p.name == name && p.retired.is_none()).map(|p| p.vol).collect();
            pkgs.push(Pkg { name: String::from(name), vol, files, bytes, span: kept, retired: None });
            old
        };
        for v in old {
            self.retire(v, gone.clone());
        }
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(files)
    }

    pub fn drop_layer(&self, name: &str, gone: Option<String>) -> bool {
        let vol = PKGS.lock().iter().find(|p| p.name == name && p.retired.is_none()).map(|p| p.vol);
        let Some(vol) = vol else { return false };
        self.retire(vol, gone);
        GENERATION.fetch_add(1, Ordering::AcqRel);
        true
    }

    fn retire(&self, vol: usize, gone: Option<String>) {
        crate::task::forget_files(|id| vol_of(id) == vol);
        overlay::forget(vol);
        if let Some(p) = PKGS.lock().iter_mut().find(|p| p.vol == vol) {
            p.retired = Some(gone);
        }
        self.sweep_layers();
    }

    pub(super) fn sweep_layers(&self) {
        if !PKGS.lock().iter().any(|p| p.retired.is_some()) {
            return;
        }
        self.prune();
        let done: Vec<(usize, Option<String>)> = {
            let pkgs = PKGS.lock();
            pkgs.iter().filter(|p| p.retired.is_some() && !in_use(p.vol)).map(|p| (p.vol, p.retired.clone().flatten())).collect()
        };
        for (vol, file) in done {
            PKGS.lock().retain(|p| p.vol != vol);
            self.mounts.borrow_mut().retain(|m| m.vol != vol);
            notify::unmount(|id| vol_of(id) == vol);
            if let Some(path) = file
                && let Ok(id) = self.resolve(ROOT, &path)
            {
                let _ = self.remove(id, false);
            }
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn layer_of(&self, id: Id) -> Option<String> {
        let vol = vol_of(id);
        if vol == 0 {
            return None;
        }
        PKGS.lock().iter().find(|p| p.vol == vol && p.retired.is_none()).map(|p| p.name.clone())
    }

    pub fn has_layer(&self, name: &str) -> bool {
        PKGS.lock().iter().any(|p| p.name == name && p.retired.is_none())
    }

    pub fn layer_span(&self, name: &str) -> Option<Span> {
        PKGS.lock().iter().find(|p| p.name == name && p.retired.is_none()).map(|p| p.span.clone())
    }

    pub fn retiring(&self, name: &str) -> bool {
        PKGS.lock().iter().any(|p| p.name == name && p.retired.is_some())
    }
}

pub fn usage() -> (usize, usize, u64) {
    let pkgs = PKGS.lock();
    pkgs.iter().filter(|p| p.retired.is_none()).fold((0, 0, 0), |(n, f, b), p| (n + 1, f + p.files, b + p.bytes))
}
