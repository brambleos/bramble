use alloc::vec::Vec;

pub use bramble_draw::art::*;

use crate::gfx::{self, Surface, rgba};

struct AppArt {
    path: alloc::string::String,
    mtime: u64,
    len: u64,
    art: Option<alloc::sync::Arc<Surface>>,
}

static APP_ART: crate::sync::SpinLock<Vec<AppArt>> = crate::sync::SpinLock::new(Vec::new());

fn app_art(path: &str) -> Option<alloc::sync::Arc<Surface>> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok().filter(|m| !m.is_dir())?;
    let (mtime, len) = (m.mtime().max(0) as u64, m.len());
    if let Some(a) = APP_ART.lock().iter().find(|a| a.path == path && a.mtime == mtime && a.len == len) {
        return a.art.clone();
    }
    let has = super::launchpad::head(path).and_then(|h| crate::app::manifest_value(&h, "icon")).is_some();
    let art = if has { super::decoder::app_icon(path).map(alloc::sync::Arc::new) } else { None };
    let mut cache = APP_ART.lock();
    cache.retain(|a| a.path != path);
    cache.push(AppArt { path: path.into(), mtime, len, art: art.clone() });
    art
}

pub fn has_app_icon(path: &str) -> bool {
    app_art(path).is_some()
}

pub const CALENDAR_APP: &str = "/System/Applications/calendar.app";
pub const SYSINFO_APP: &str = "/System/Applications/sysinfo.app";
pub const ABOUT_APP: &str = "/System/Applications/about.app";
pub const SETTINGS_APP: &str = "/System/Applications/settings.app";
pub const FILES_APP: &str = "/System/Applications/files.app";

pub fn app_icon_for(size: i32, path: &str, title: &str) -> Surface {
    if path == CALENDAR_APP {
        let c = crate::clock::civil(super::prefs::local(crate::clock::now()));
        return calendar_icon(size, c.day, crate::clock::DAYS[c.weekday]);
    }
    if path == FILES_APP {
        return files_icon(size);
    }
    if path == SETTINGS_APP {
        return settings_icon(size);
    }
    if path == SYSINFO_APP || path == ABOUT_APP {
        return sysinfo_icon(size);
    }
    let Some(art) = app_art(path) else { return app_icon(size, title) };
    let (mut s, body) = icon_canvas(size);
    let picture = scale(&art, body.w, body.h);
    let r = squircle_radius(body.w as f32);
    let mask = coverage(body.w, body.h, r);
    for y in 0..body.h {
        let row = (y * body.w) as usize;
        let at = ((body.y + y) * s.w + body.x) as usize;
        for (x, (&c, &p)) in mask[row..row + body.w as usize].iter().zip(&picture.px[row..row + body.w as usize]).enumerate() {
            if c != 0 {
                s.px[at + x] = gfx::blend(s.px[at + x], gfx::with_alpha(p, (p >> 24) * c as u32 / 255));
            }
        }
    }
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 50));
    s
}

struct Coverage {
    w: i32,
    h: i32,
    r: u32,
    a: alloc::sync::Arc<Vec<u8>>,
}

static MASKS: crate::sync::SpinLock<Vec<Coverage>> = crate::sync::SpinLock::new(Vec::new());

fn coverage(w: i32, h: i32, r: f32) -> alloc::sync::Arc<Vec<u8>> {
    if let Some(m) = MASKS.lock().iter().find(|m| m.w == w && m.h == h && m.r == r.to_bits()) {
        return m.a.clone();
    }
    let a: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| (gfx::rounded_coverage(w, h, r, x, y) * 255.0) as u8)).collect();
    let a = alloc::sync::Arc::new(a);
    let mut masks = MASKS.lock();
    if masks.len() >= 8 {
        masks.remove(0);
    }
    masks.push(Coverage { w, h, r: r.to_bits(), a: a.clone() });
    a
}
