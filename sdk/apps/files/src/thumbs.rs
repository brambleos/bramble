


use crate::gfx::Surface;
use std::sync::Mutex;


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

static CACHE: Mutex<Cache> = Mutex::new(Cache { items: Vec::new(), clock: 0 });

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Drawn,
    Failed,
    Missing,
}

pub fn draw(path: &str, mtime: u64, size: i32, f: impl FnOnce(&Surface)) -> Look {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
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

pub fn make(path: &str, mtime: u64, size: i32) -> bool {
    let len = std::fs::metadata(path).ok().filter(|m| !m.is_dir()).map(|m| m.len());
    let pic = match len {
        Some(n) if n <= FILE_MAX => match crate::decoder::request(path, size, size, false) {
            crate::decoder::Ask::Ready(r) => r.ok().map(|p| p.surface),
            crate::decoder::Ask::Waiting => return false,
        },
        _ => None,
    };
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.clock += 1;
    let used = c.clock;
    c.items.retain(|t| !(t.path == path && t.size == size));
    if c.items.len() >= LIMIT
        && let Some(oldest) = c.items.iter().enumerate().min_by_key(|(_, t)| t.used).map(|(i, _)| i)
    {
        c.items.swap_remove(oldest);
    }
    c.items.push(Thumb { path: path.to_string(), mtime, size, pic, used });
    true
}

pub fn forget(path: &str) {
    let prefix = format!("{path}/");
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).items.retain(|t| t.path != path && !t.path.starts_with(&prefix));
}
