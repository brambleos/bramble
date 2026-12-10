use alloc::string::String;

use crate::winserver::decoder::{self, Peek};
use crate::syscall::{EAGAIN, EFAULT, EINVAL, EIO, ENOENT, ENOMEM, ERANGE, ETIMEDOUT};
use crate::task::Task;

pub const P_ASK: u64 = 0;
pub const P_TAKE: u64 = 1;
pub const P_BUSY: u64 = 3;

const FILL: u64 = 1;
const ICON: u64 = 2;
const PATH_MAX: u64 = 1024;
const SIDE_MAX: u64 = 8192;

fn code(why: &str) -> i64 {
    if why.contains("too long") {
        ETIMEDOUT
    } else if why.contains("memory") {
        ENOMEM
    } else if why.contains("not found") || why.contains("missing") || why.contains("gone") {
        ENOENT
    } else {
        EIO
    }
}

fn path(task: &Task, at: u64, len: u64) -> Option<String> {
    if len == 0 || len > PATH_MAX {
        return None;
    }
    let raw = task.read(at, len)?;
    String::from_utf8(raw).ok().filter(|p| p.starts_with('/'))
}

pub fn op(task: &mut Task, a: [u64; 6]) -> i64 {
    match a[0] {
        P_BUSY => i64::from(decoder::busy()),
        P_ASK | P_TAKE => {
            let Some(path) = path(task, a[1], a[2]) else { return EINVAL };
            let (w, h) = ((a[3] >> 32).min(SIDE_MAX) as i32, (a[3] & 0xFFFF_FFFF).min(SIDE_MAX) as i32);
            let (fill, icon) = (a[4] & FILL != 0, a[4] & ICON != 0);
            if a[0] == P_ASK {
                return match decoder::peek(&path, w, h, fill, icon) {
                    Peek::Waiting => EAGAIN,
                    Peek::Failed(why) => code(&why),
                    Peek::Ready(pw, ph) => ((pw as i64) << 32) | ph as i64,
                };
            }
            let Some(s) = decoder::take(&path, w, h, fill, icon) else { return ERANGE };
            let bytes: &[u8] = unsafe { core::slice::from_raw_parts(s.px.as_ptr() as *const u8, s.px.len() * 4) };
            if !task.write(a[5], bytes) {
                return EFAULT;
            }
            ((s.w as i64) << 32) | s.h as i64
        }
        _ => EINVAL,
    }
}
