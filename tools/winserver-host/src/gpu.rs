use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::gfx::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plane {
    pub addr: usize,
    pub stride: usize,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub opaque: bool,
    pub alpha: u8,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
pub static MOVES: Mutex<Vec<(Option<Plane>, Option<Rect>)>> = Mutex::new(Vec::new());
pub static READING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub fn set_active(on: bool) {
    ACTIVE.store(on, Ordering::SeqCst);
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

pub fn move_cursor(plane: Option<Plane>, from: Option<Rect>) {
    MOVES.lock().unwrap().push((plane, from));
}

pub fn showing_cursor(base: usize, len: usize) -> bool {
    READING.lock().unwrap().iter().any(|&a| a >= base && a < base + len)
}
