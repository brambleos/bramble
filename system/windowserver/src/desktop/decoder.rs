use alloc::string::String;
use alloc::vec::Vec;

use crate::gfx::Surface;
use crate::sys;

const FILL: u64 = 1;
const ICON: u64 = 2;
const WAIT_US: u64 = 9_000_000;

pub struct Picture {
    pub surface: Surface,
}

pub enum Ask {
    Ready(Result<Picture, String>),
    Waiting,
}

fn why(r: i64) -> String {
    String::from(match r {
        -110 => "The picture took too long to read.",
        -12 => "There isn't enough memory to open the picture.",
        -2 => "The picture is missing.",
        _ => "The picture couldn't be read.",
    })
}

fn ask(path: &str, w: i32, h: i32, flags: u64) -> Ask {
    let size = ((w.max(1) as u64) << 32) | h.max(1) as u64;
    let r = sys::call(sys::WS_PICTURE, [sys::P_ASK, path.as_ptr() as u64, path.len() as u64, size, flags, 0]);
    if r == sys::EAGAIN {
        return Ask::Waiting;
    }
    if r < 0 {
        return Ask::Ready(Err(why(r)));
    }
    let (pw, ph) = ((r >> 32) as usize, (r & 0xFFFF_FFFF) as usize);
    let mut px: Vec<u32> = Vec::new();
    if px.try_reserve_exact(pw * ph).is_err() {
        return Ask::Ready(Err(why(-12)));
    }
    px.resize(pw * ph, 0);
    let r = sys::call(sys::WS_PICTURE, [sys::P_TAKE, path.as_ptr() as u64, path.len() as u64, size, flags, px.as_mut_ptr() as u64]);
    if r < 0 || (r >> 32) as usize != pw || (r & 0xFFFF_FFFF) as usize != ph {
        return Ask::Ready(Err(why(r.min(-5))));
    }
    Ask::Ready(Ok(Picture { surface: Surface { w: pw as i32, h: ph as i32, px } }))
}

pub fn request(path: &str, w: i32, h: i32, fill: bool) -> Ask {
    ask(path, w, h, if fill { FILL } else { 0 })
}

std::thread_local!(static QUIET: core::cell::Cell<bool> = const { core::cell::Cell::new(false) });

pub fn quiet() {
    QUIET.with(|q| q.set(true));
}

fn wait(path: &str, w: i32, h: i32, flags: u64) -> Result<Surface, String> {
    let end = crate::timer::deadline_us(WAIT_US);
    loop {
        match ask(path, w, h, flags) {
            Ask::Ready(r) => return r.map(|p| p.surface),
            Ask::Waiting if crate::timer::now() >= end => return Err(why(-110)),
            Ask::Waiting if QUIET.with(core::cell::Cell::get) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Ask::Waiting => sys::wait_until(crate::timer::deadline_us(20_000)),
        }
    }
}

pub fn picture_now(path: &str, w: i32, h: i32, fill: bool) -> Result<Surface, String> {
    wait(path, w, h, if fill { FILL } else { 0 })
}

pub fn app_icon(path: &str) -> Option<Surface> {
    wait(path, 0, 0, ICON).ok()
}

pub fn busy() -> bool {
    sys::call(sys::WS_PICTURE, [sys::P_BUSY, 0, 0, 0, 0, 0]) > 0
}
