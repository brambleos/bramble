use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::picture;
use crate::gfx::Surface;
use crate::sync::SpinLock;
use crate::vfs;

const LIMIT: usize = 192;
const FILE_MAX: u64 = 24 << 20;

struct Thumb {
    path: String,
    mtime: u64,
    size: i32,
    pic: Option<Surface>,
    used: u64,
}

struct Cache {
    items: Vec<Thumb>,
    clock: u64,
}

static CACHE: SpinLock<Cache> = SpinLock::new(Cache { items: Vec::new(), clock: 0 });

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Drawn,
    Failed,
    Missing,
}

pub fn draw(path: &str, mtime: u64, size: i32, f: impl FnOnce(&Surface)) -> Look {
    let mut c = CACHE.lock();
    c.clock += 1;
    let now = c.clock;
    match c.items.iter_mut().find(|t| t.path == path && t.mtime == mtime && t.size == size) {
        Some(t) => {
            t.used = now;
            match &t.pic {
                Some(p) => {
                    f(p);
                    Look::Drawn
                }
                None => Look::Failed,
            }
        }
        None => Look::Missing,
    }
}

pub fn make(path: &str, mtime: u64, size: i32) {
    let len = vfs::with(|fs| fs.resolve(vfs::ROOT, path).ok().and_then(|id| fs.node(id)).map(|n| n.len)).flatten();
    let pic = match len {
        Some(n) if n <= FILE_MAX => picture::load(path, size, size, false).ok(),
        _ => None,
    };
    let mut c = CACHE.lock();
    c.clock += 1;
    let used = c.clock;
    c.items.retain(|t| !(t.path == path && t.size == size));
    if c.items.len() >= LIMIT
        && let Some(oldest) = c.items.iter().enumerate().min_by_key(|(_, t)| t.used).map(|(i, _)| i)
    {
        c.items.swap_remove(oldest);
    }
    c.items.push(Thumb { path: path.to_string(), mtime, size, pic, used });
}

pub fn forget(path: &str) {
    let prefix = alloc::format!("{path}/");
    CACHE.lock().items.retain(|t| t.path != path && !t.path.starts_with(&prefix));
}
