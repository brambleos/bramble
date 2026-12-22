// The plates behind the glass. The material itself is `bramble_draw::glass`,
// shared with the apps; what is here is the windowserver's half of it: a
// blurred copy of the screen under each panel, made once and kept, because the
// desktop is the only thing that can see what is behind a surface.
//
// A plate is the expensive part, so it is cached twice over: by the rectangle and
// the ink it belongs to, and by what was gathered for it. A panel over the
// wallpaper is frosted from the wallpaper and thrown away only when the wallpaper,
// the appearance or the interface scale changes. A panel with windows behind it
// also carries the desktop's scene number, which moves when a window paints,
// moves, opens or closes - so dragging a window under the Dock remakes the Dock's
// plate once per damage batch, and a still desktop remakes nothing.
//
// The blur itself runs at a quarter of the panel's size, which is what the menu
// bar's frost already does for the same reason: see [`veil`].

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use bramble_draw::glass;
use bramble_draw::{Rect, Surface};

use super::veil;

/// How far outside a panel the backdrop has to be gathered. The box blur
/// smudges [`veil::RADIUS`] small pixels in per pass, so a plate takes a margin
/// of passes plus one and cuts it away again.
pub const MARGIN: i32 = ((veil::RADIUS * veil::PASSES + 1) * veil::SHRINK) as i32;

/// A blurred copy of one rectangle of the screen, at full size and ready to be
/// laid under a panel of exactly that size.
pub struct Plate {
    key: Key,
    sur: Arc<Surface>,
}

#[derive(PartialEq)]
struct Key {
    at: Rect,
    ink: u64,
    scene: u64,
}

/// What a plate was frosted from, and how fresh it has to be.
pub enum Behind {
    /// The wallpaper alone. One plate serves every panel standing on it, and it
    /// only changes with the wallpaper, the appearance or the interface scale.
    Wall,
    /// The desktop as it stands, windows and all. `scene` is the desktop's
    /// count of changes to them: a plate with an older number is remade.
    Scene(u64),
}

static PLATES: crate::sync::SpinLock<Vec<Plate>> = crate::sync::SpinLock::new(Vec::new());
/// Bumped whenever the wallpaper, the appearance or the scale changes, which is
/// what invalidates every plate including the ones that hold no scene number.
static WALL_GEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Forget every plate. Called when the backdrop under them all changed.
pub fn drop_plates() {
    WALL_GEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    PLATES.lock().clear();
}

/// The plate for one rectangle. On a miss, `gather` is called with a surface
/// big enough for the rectangle plus the margin the blur reaches into, in that
/// surface's own coordinates, and fills it with what is on the screen there. On
/// a hit it is not called at all, which is the point: a panel over a desktop
/// that has not moved does not blur anything again. `Behind::Scene` marks the
/// plate with the desktop's scene number, so it cannot share a key with one
/// frosted from a different state of the windows.
pub fn plate(what: Behind, at: Rect, ink: &Ink, screen: Rect, gather: &dyn Fn(&mut Surface, Rect)) -> Arc<Surface> {
    let key = Key {
        at,
        ink: ink.id() ^ (WALL_GEN.load(core::sync::atomic::Ordering::Relaxed) << 8),
        scene: match what {
            Behind::Wall => 0,
            Behind::Scene(s) => s,
        },
    };
    if let Some(p) = PLATES.lock().iter().find(|p| p.key == key) {
        return p.sur.clone();
    }
    let started = crate::timer::now();
    let full = at.grow(MARGIN).intersect(&screen);
    // None of the blur happens on the panel's pixels: the gathered rectangle
    // goes down to a quarter, is box blurred there, and is grown back once. The
    // gathering and the shrinking are shared out in strips of whole small lines,
    // so the desktop's own core does not do all of a large panel alone.
    let (sw, sh) = ((full.w as usize).div_ceil(veil::SHRINK), (full.h as usize).div_ceil(veil::SHRINK));
    let mut small = veil::Small { w: sw, h: sh, px: vec![[0u32; 3]; sw * sh] };
    let jobs = (crate::pool::online().max(1) * 2).min(sh.max(1));
    let deep = sh.div_ceil(jobs);
    {
        let out = super::Shared(small.px.as_mut_ptr() as *const [u32; 3]);
        let ask = super::Shared(&gather as *const &dyn Fn(&mut Surface, Rect));
        crate::pool::parallel(jobs, &|i| {
            let (y0, y1) = ((i * deep).min(sh), ((i + 1) * deep).min(sh));
            if y0 >= y1 {
                return;
            }
            let top = (y0 * veil::SHRINK) as i32;
            let strip = Rect::new(full.x, full.y + top, full.w, ((y1 * veil::SHRINK) as i32).min(full.h) - top);
            let mut cut = Surface::new(strip.w, strip.h, 0xFF00_0000);
            // Safety: the desktop stands still while its own thread waits here, and
            // every strip writes its own lines of the small copy.
            unsafe {
                (*ask.get())(&mut cut, strip);
                let lines = veil::shrink(&cut);
                core::slice::from_raw_parts_mut((out.get() as *mut [u32; 3]).add(y0 * sw), (y1 - y0) * sw).copy_from_slice(&lines.px);
            }
        });
    }
    veil::blur(&mut small, veil::RADIUS, veil::PASSES);
    vivid(&mut small, ink.vivid);
    let mut sur = Surface::new(at.w, at.h, 0xFF00_0000);
    grow(&small, full, at, ink.lift, &mut sur.px);
    let out = Arc::new(sur);
    let us = crate::timer::ticks_to_us(crate::timer::now() - started);
    crate::println!("desktop: glass plate {}x{} gathered and blurred in {}.{} ms", at.w, at.h, us / 1000, us % 1000 / 100);
    let mut plates = PLATES.lock();
    // An older state of the desktop does not come back, so a plate of the same
    // place from one is of no use, and it would push out those of the menu bar
    // and the Dock.
    plates.retain(|p| p.key == key || (p.key.at, p.key.ink) != (key.at, key.ink));
    if !plates.iter().any(|p| p.key == key) {
        while plates.len() >= 6 {
            plates.remove(0);
        }
        plates.push(Plate { key, sur: out.clone() });
    }
    out
}

/// Pull the colours of the small copy away from their own grey. A sixteenth of the
/// panel's pixels, once per plate: under 0.1 ms for a Dock.
fn vivid(small: &mut veil::Small, by: u32) {
    if by == 256 {
        return;
    }
    let k = by as i32;
    for p in &mut small.px {
        let grey = ((p[0] * 77 + p[1] * 150 + p[2] * 29) >> 8) as i32;
        for c in p.iter_mut() {
            *c = (grey + (((*c as i32 - grey) * k) >> 8)).clamp(0, 0xFF0) as u32;
        }
    }
}

/// Grow the part of `small` that covers `at` back to full size. `small` covers
/// `full`, so the rectangle has to be cut out of it first - [`veil::grow_rows`]
/// maps a small over the whole of its target, and the margin must not be
/// stretched into the panel with it.
fn grow(small: &veil::Small, full: Rect, at: Rect, lift: u32, out: &mut [u32]) {
    let (w, h) = (at.w as usize / veil::SHRINK + 1, at.h as usize / veil::SHRINK + 1);
    let (x0, y0) = ((at.x - full.x) as usize / veil::SHRINK, (at.y - full.y) as usize / veil::SHRINK);
    let (x0, y0) = (x0.min(small.w.saturating_sub(1)), y0.min(small.h.saturating_sub(1)));
    let mut cut = veil::Small { w, h, px: vec![[0u32; 3]; w * h] };
    for y in 0..h {
        let sy = (y0 + y as usize).min(small.h - 1);
        for x in 0..w {
            cut.px[(y * w + x) as usize] = small.px[sy * small.w + (x0 + x as usize).min(small.w - 1)];
        }
    }
    let jobs = (crate::pool::online().max(1) * 2).min(at.h.max(1) as usize);
    let deep = (at.h as usize).div_ceil(jobs) as i32;
    let px = super::Shared(out.as_mut_ptr() as *const u32);
    let src = &cut;
    crate::pool::parallel(jobs, &|i| {
        let (y0, y1) = ((i as i32 * deep).min(at.h), ((i as i32 + 1) * deep).min(at.h));
        if y0 < y1 {
            // Safety: every job has its own lines of the surface.
            let rows = unsafe { core::slice::from_raw_parts_mut((px.get() as *mut u32).add((y0 * at.w) as usize), ((y1 - y0) * at.w) as usize) };
            veil::grow_rows(src, at.w, at.h, lift, rows, y0, y1);
        }
    });
}



pub use glass::{Ink, capsule, dock, ink, panel, edge, sheet, sheet_over_part, sheet_over_rows, sheet_part, menu, tile};
