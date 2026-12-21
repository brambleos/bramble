//! The kernel side of Screen Sharing. One trusted, root-only daemon (vncd)
//! attaches to a shared slot page. While it has a viewer, every finished
//! frame lands in that page with the rectangles that changed, and the daemon
//! is woken on a futex. The daemon hands keys, a pointer, modifier state and
//! the clipboard back through the same doors USB uses. With no viewer, a
//! frame costs noting what it is made of, so that a viewer who comes to a
//! still screen has something to look at.

use alloc::format;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

use crate::sync::SpinLock;
use crate::syscall::{EBUSY, EFAULT, EINVAL, ENOENT, ENOMEM, EPERM};
use crate::task::{Object, Task};
use crate::{input, process, timer};

use super::check::{Buffer, Placed};
use super::relay::Host;
use super::ENODEV;

const PAGE: u64 = 4096;

/// Where the daemon may live: the signed package, or a system install.
pub const PATHS: [&str; 2] = [
    "/Packages/vnc-server.app",
    "/System/Library/CoreServices/vncd.app",
];

// The slot page, little-endian words. SEQ is the daemon's futex word. GEN
// gets the new number before the page is touched and SEQ after it, so a reader
// who finds both the same before and after has read one whole frame.
//
//   0 SEQ   4 GEN   8 width   12 height   16 everything changed
//   20 number of planes   24 number of rectangles
//   32 planes, from the bottom up: buffer, stamp (two words), start in the
//      buffer in bytes, x, y, w, h, opacity 0 to 255 with bit 8 for a plane
//      whose pixels have no alpha of their own
//   then the rectangles that changed: x, y, w, h
const PLANES_AT: usize = 32;
const PLANE_BYTES: usize = 36;
const PLANE_MAX: usize = 16;
const RECTS_AT: usize = PLANES_AT + PLANE_MAX * PLANE_BYTES;
const RECT_MAX: usize = 24;
const USED: usize = RECTS_AT + RECT_MAX * 16;
const OPAQUE: u32 = 1 << 8;

pub const I_ATTACH: u64 = 0;
pub const I_DETACH: u64 = 1;
pub const I_MAP: u64 = 2;
pub const I_UNMAP: u64 = 3;
pub const I_KEY: u64 = 4;
pub const I_POINTER: u64 = 5;
pub const I_MODS: u64 = 6;
pub const I_CURSOR: u64 = 7;
pub const I_CLIP_GET: u64 = 8;
pub const I_CLIP_SET: u64 = 9;
pub const I_VIEWERS: u64 = 10;
pub const I_INFO: u64 = 11;

/// The daemon's door: its own grant, never the window server's.
pub fn op(task: &mut Task, caller: u32, permissions: u32, a: [u64; 6]) -> i64 {
    if permissions & crate::app::PERM_VNC == 0 {
        return EPERM;
    }
    match a[0] {
        I_ATTACH => attach(task, caller),
        _ if !VNC.lock().0.belongs_to(caller) => EPERM,
        I_MAP => map_buffer(task, a[1] as u32, a[2]),
        I_DETACH => detach(task),
        I_UNMAP if a[1] == 0 || a[2] == 0 => EINVAL,
        I_UNMAP => task.munmap(a[1], a[2]).map_or(EINVAL, |_| 0),
        I_KEY => {
            input::key(a[1] as u8, a[2] != 0, a[3] as u8, timer::now());
            0
        }
        I_POINTER => {
            input::vnc_mouse(a[1] as u8, a[2] as i32, a[3] as i32, a[4] as i32);
            0
        }
        I_MODS => {
            input::set_modifiers(a[1] as u8);
            0
        }
        I_CURSOR => cursor_image(task, a[1], a[2]),
        I_VIEWERS => viewers_set(a[1] as u32),
        I_INFO => info(task, a[1], a[2]),
        _ => EINVAL,
    }
}

/// The clipboard, through the relay's one clip: the daemon and the desktop
/// share it the same way the windowserver does.
pub fn clip(task: &mut Task, caller: u32, permissions: u32, a: [u64; 6], host: &mut Host) -> i64 {
    if permissions & crate::app::PERM_VNC == 0 || !VNC.lock().0.belongs_to(caller) {
        return EPERM;
    }
    match a[0] {
        I_CLIP_GET => host.clip_get_into(task, a[1], a[2]),
        I_CLIP_SET => host.clip_set_from(task, a[1], a[2]),
        _ => EINVAL,
    }
}

type Area = (i32, i32, i32, i32);

struct Slot {
    object: Rc<Object>,
    at: u64,
    key: u64,
    seq: u32,
    pid: u32,
}

#[derive(Clone, Copy, PartialEq)]
struct Plane {
    buffer: u32,
    stamp: u64,
    start: u32,
    area: Area,
    look: u32,
}

/// What the screen shows: its size and its planes from the bottom up.
#[derive(Clone, Copy)]
struct Shown {
    w: u32,
    h: u32,
    n: usize,
    planes: [Plane; PLANE_MAX],
}

struct Vnc {
    slot: Option<Slot>,
    viewers: u32,
    shown: Shown,
}

impl Vnc {
    fn belongs_to(&self, caller: u32) -> bool {
        self.slot.as_ref().is_some_and(|s| s.pid == caller)
    }

    fn reset(&mut self) {
        self.slot = None;
        self.viewers = 0;
    }
}

struct VncBox(Vnc);

// The slot page's object is kernel memory, not thread-owned data; the lock is
// what keeps it sound.
unsafe impl Send for VncBox {}

static VNC: SpinLock<VncBox> = SpinLock::new(VncBox(Vnc {
    slot: None,
    viewers: 0,
    shown: Shown { w: 0, h: 0, n: 0, planes: [Plane { buffer: 0, stamp: 0, start: 0, area: (0, 0, 0, 0), look: 0 }; PLANE_MAX] },
}));

/// The grant: a system program, root, out of one of the daemon's paths.
pub fn granted(by_system: bool, path: &str, uid: u32) -> bool {
    by_system && uid == 0 && PATHS.contains(&path)
}

/// One finished frame in the CPU path: the backing buffer is the whole
/// composited screen and the damage is the list the kernel was asked to copy.
pub fn frame_cpu(b: &Buffer, rects: &[Area], w: u32, h: u32) {
    let v = &mut VNC.lock().0;
    v.shown = Shown { w, h, n: 1, ..v.shown };
    v.shown.planes[0] = Plane { buffer: b.id, stamp: b.stamp, start: 0, area: (0, 0, w as i32, h as i32), look: OPAQUE | 255 };
    emit(v, Some(rects));
}

/// One finished frame in the GPU path: the planes the engine blends.
pub fn frame_gpu(placed: &[Placed], owned: &[Buffer], w: u32, h: u32) {
    let v = &mut VNC.lock().0;
    let old = v.shown;
    v.shown = Shown { w, h, n: 0, ..old };
    let mut changed = Vec::new();
    for p in placed.iter().take(PLANE_MAX) {
        let Some(b) = owned.iter().find(|b| b.id == p.buffer) else { continue };
        let new = Plane {
            buffer: b.id,
            stamp: b.stamp,
            start: (p.addr - b.base) as u32,
            area: (p.x, p.y, p.w, p.h),
            look: u32::from(p.opaque) * OPAQUE | u32::from(p.alpha),
        };
        let before = old.planes[v.shown.n];
        if p.fresh || new != before {
            changed.push(new.area);
            if new.area != before.area {
                changed.push(before.area);
            }
        }
        v.shown.planes[v.shown.n] = new;
        v.shown.n += 1;
    }
    let same_screen = (old.w, old.h, old.n) == (w, h, v.shown.n);
    emit(v, same_screen.then_some(&changed));
}

/// Put what is shown into the slot page and wake the daemon. `None` says that
/// everything changed.
fn emit(v: &mut Vnc, rects: Option<&[Area]>) {
    if v.viewers == 0 {
        return;
    }
    let Some(slot) = v.slot.as_mut().filter(|s| process::alive(s.pid)) else { return v.reset() };
    let rects = rects.filter(|r| r.len() <= RECT_MAX);
    let mut page = [0u8; USED];
    let mut put = |at: usize, words: &[u32]| {
        for (to, w) in page[at..].chunks_exact_mut(4).zip(words) {
            to.copy_from_slice(&w.to_le_bytes());
        }
    };
    let s = &v.shown;
    put(8, &[s.w, s.h, u32::from(rects.is_none()), s.n as u32, rects.map_or(0, |r| r.len() as u32)]);
    for (i, p) in s.planes[..s.n].iter().enumerate() {
        let (x, y, w, h) = p.area;
        put(PLANES_AT + i * PLANE_BYTES, &[p.buffer, p.stamp as u32, (p.stamp >> 32) as u32, p.start, x as u32, y as u32, w as u32, h as u32, p.look]);
    }
    for (i, &(x, y, w, h)) in rects.unwrap_or(&[]).iter().enumerate() {
        put(RECTS_AT + i * 16, &[x as u32, y as u32, w as u32, h as u32]);
    }
    slot.seq = slot.seq.wrapping_add(1);
    let seq = slot.seq.to_le_bytes();
    slot.object.write(4, &seq);
    fence(Ordering::SeqCst);
    slot.object.write(8, &page[8..]);
    fence(Ordering::SeqCst);
    slot.object.write(0, &seq);
    crate::shell::futex_post(slot.key);
}

/// The daemon attaches: it gets the slot page to read.
fn attach(task: &mut Task, caller: u32) -> i64 {
    let v = &mut VNC.lock().0;
    if v.slot.as_ref().is_some_and(|s| process::alive(s.pid)) {
        return EBUSY;
    }
    v.reset();
    let object = Object::new(PAGE);
    object.pin(true);
    object.write(0, &[0u8; PAGE as usize]);
    let Ok(at) = task.map_object(0, PAGE, 1, 1, (object.clone(), 0, false)) else {
        return ENOMEM;
    };
    let key = object.futex_key(0);
    v.slot = Some(Slot { object, at, key, seq: 0, pid: caller });
    at as i64
}

fn detach(task: &mut Task) -> i64 {
    let v = &mut VNC.lock().0;
    if let Some(s) = &v.slot {
        let _ = task.munmap(s.at, PAGE);
    }
    v.reset();
    0
}

/// Map one display buffer so the daemon can read it. The answer is the address
/// (8 bytes), the buffer, its stride, its stamp (8 bytes), width and height.
fn map_buffer(task: &mut Task, id: u32, out: u64) -> i64 {
    let Some((b, object)) = super::display_buffer(id) else {
        return ENOENT;
    };
    let len = (b.bytes() as u64).next_multiple_of(PAGE);
    let Ok(at) = task.map_object(0, len, 1, 1, (object, 0, false)) else {
        return ENOMEM;
    };
    let mut a = Vec::with_capacity(32);
    a.extend_from_slice(&at.to_le_bytes());
    a.extend_from_slice(&b.id.to_le_bytes());
    a.extend_from_slice(&(b.stride as u32).to_le_bytes());
    a.extend_from_slice(&b.stamp.to_le_bytes());
    a.extend_from_slice(&b.w.to_le_bytes());
    a.extend_from_slice(&b.h.to_le_bytes());
    if !task.write(out, &a) {
        let _ = task.munmap(at, len);
        return EFAULT;
    }
    0
}

/// The pointer's picture for the viewer's own pointer: its number (8 bytes),
/// width, height, hot spot, then the pixels, or nothing but the 24 bytes when
/// they do not fit.
fn cursor_image(task: &mut Task, at: u64, len: u64) -> i64 {
    let (key, w, h, hot, px) = crate::cursor::picture();
    let mut a = key.to_le_bytes().to_vec();
    [w, h, hot.0, hot.1].iter().for_each(|v| a.extend_from_slice(&v.to_le_bytes()));
    px.iter().flatten().for_each(|p| a.extend_from_slice(&p.to_le_bytes()));
    let fits = if a.len() as u64 <= len { a.len() } else { 24 };
    if len < 24 {
        return EINVAL;
    }
    if task.write(at, &a[..fits]) { 0 } else { EFAULT }
}

/// How many viewers there are. The first one gets the screen as it is now.
fn viewers_set(n: u32) -> i64 {
    let v = &mut VNC.lock().0;
    let first = v.viewers == 0 && n > 0;
    v.viewers = n;
    if first && v.shown.n > 0 {
        emit(v, None);
    }
    0
}

/// The screen and its name, for the ServerInit the daemon sends.
fn info(task: &mut Task, at: u64, len: u64) -> i64 {
    let Some(fb) = crate::gpu::framebuffer() else {
        return ENODEV;
    };
    let name = crate::syscall::hostname();
    let text = format!("{name}: Bramble ({0}x{1})", fb.width, fb.height);
    let mut line = [0u8; 64];
    line[..text.len().min(64)].copy_from_slice(&text.as_bytes()[..text.len().min(64)]);
    let layout = input::layout().index() as u32;
    let mut out = Vec::with_capacity(8 + 64 + 4);
    out.extend_from_slice(&fb.width.to_le_bytes());
    out.extend_from_slice(&fb.height.to_le_bytes());
    out.extend_from_slice(&line);
    out.extend_from_slice(&layout.to_le_bytes());
    let n = out.len().min(len as usize);
    if !task.write(at, &out[..n]) {
        return EFAULT;
    }
    out.len() as i64
}
