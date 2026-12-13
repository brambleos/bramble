use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

use bramble_gui::image::{self, Image};

use crate::gfx::Surface;

const WORKERS: usize = 2;
const QUEUE_MAX: usize = 64;
const DONE_MAX: usize = 32;
const HEAD: u64 = 64 << 10;
const PREVIEW_MAX: i32 = 320;

pub struct Picture {
    pub surface: Surface,
    pub source: Option<(u32, u32)>,
}

pub enum Ask {
    Ready(Result<Picture, String>),
    Waiting,
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    path: String,
    w: i32,
    h: i32,
    fill: bool,
}

struct State {
    queue: VecDeque<Key>,
    busy: Vec<Key>,
    done: VecDeque<(Key, Result<Picture, String>)>,
    started: bool,
}

static STATE: Mutex<State> = Mutex::new(State { queue: VecDeque::new(), busy: Vec::new(), done: VecDeque::new(), started: false });
static WAKE: Condvar = Condvar::new();

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn key(path: &str, w: i32, h: i32, fill: bool) -> Key {
    Key { path: String::from(path), w: w.max(1), h: h.max(1), fill }
}

fn surface(img: Image) -> Surface {
    Surface { w: img.w as i32, h: img.h as i32, px: img.px }
}

fn decode(data: &[u8], w: u32, h: u32, fill: bool) -> Result<Picture, String> {
    let source = image::probe(data).map(|(_, w, h)| (w, h));
    let run = std::panic::catch_unwind(|| -> Result<Image, String> {
        let img = image::decode(data, w, h).map_err(String::from)?;
        if w == 0 && h == 0 {
            return Ok(img);
        }
        Ok(if fill { image::resize_fill(&img, w, h) } else { image::resize_fit(&img, w, h) })
    });
    match run {
        Ok(Ok(img)) => Ok(Picture { surface: surface(img), source }),
        Ok(Err(e)) => Err(format!("it could not be read ({e})")),
        Err(_) => Err(String::from("it is damaged")),
    }
}

fn from_preview(k: &Key) -> Option<Picture> {
    if k.fill || k.w.max(k.h) > PREVIEW_MAX {
        return None;
    }
    let mut head = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(std::fs::File::open(&k.path).ok()?, HEAD), &mut head).ok()?;
    let source = image::probe(&head).map(|(_, w, h)| (w, h));
    let small = image::preview(&head, k.w as u32, k.h as u32)?;
    let img = image::resize_fit(&small, k.w as u32, k.h as u32);
    Some(Picture { surface: surface(img), source })
}

fn worker() {
    loop {
        let k = {
            let mut g = lock();
            loop {
                if let Some(k) = g.queue.pop_front() {
                    g.busy.push(k.clone());
                    break k;
                }
                g = WAKE.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        };
        let r = match std::panic::catch_unwind(|| from_preview(&k)).ok().flatten() {
            Some(p) => Ok(p),
            None => crate::picture::read_file(&k.path).and_then(|data| decode(&data, k.w as u32, k.h as u32, k.fill)),
        };
        let mut g = lock();
        g.busy.retain(|b| *b != k);
        if g.done.len() >= DONE_MAX {
            g.done.pop_front();
        }
        g.done.push_back((k, r));
    }
}

pub fn request(path: &str, w: i32, h: i32, fill: bool) -> Ask {
    let mut g = lock();
    let k = key(path, w, h, fill);
    if let Some(i) = g.done.iter().position(|(d, _)| *d == k)
        && let Some((_, r)) = g.done.remove(i)
    {
        return Ask::Ready(r);
    }
    if g.busy.contains(&k) || g.queue.contains(&k) {
        return Ask::Waiting;
    }
    if !g.started {
        g.started = true;
        for _ in 0..WORKERS {
            std::thread::spawn(worker);
        }
    }
    if g.queue.len() >= QUEUE_MAX {
        g.queue.pop_front();
    }
    g.queue.push_back(k);
    WAKE.notify_one();
    Ask::Waiting
}

pub fn ready(path: &str, w: i32, h: i32, fill: bool) -> bool {
    let k = key(path, w, h, fill);
    lock().done.iter().any(|(d, _)| *d == k)
}

pub fn busy() -> bool {
    let g = lock();
    !g.queue.is_empty() || !g.busy.is_empty()
}

pub fn finished() -> bool {
    !lock().done.is_empty()
}

pub fn forget(dir: &str) {
    let prefix = format!("{}/", dir.trim_end_matches('/'));
    let mut g = lock();
    g.queue.retain(|k| !k.path.starts_with(&prefix));
    g.done.retain(|(k, _)| !k.path.starts_with(&prefix));
}

pub fn picture_now(data: &[u8], w: i32, h: i32, fill: bool) -> Result<Surface, String> {
    decode(data, w.max(1) as u32, h.max(1) as u32, fill).map(|p| p.surface)
}

pub fn probe(data: &[u8]) -> Option<(u32, u32)> {
    image::probe(data).map(|(_, w, h)| (w, h))
}
