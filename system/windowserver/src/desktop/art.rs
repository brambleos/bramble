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
    let has = crate::app::manifest_head(path).and_then(|h| crate::app::manifest_value(&h, "icon")).is_some();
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
    for y in 0..body.h {
        for x in 0..body.w {
            let cov = gfx::rounded_coverage(body.w, body.h, r, x, y);
            if cov <= 0.0 {
                continue;
            }
            let p = picture.px[(y * body.w + x) as usize];
            let i = ((body.y + y) * s.w + body.x + x) as usize;
            s.px[i] = gfx::blend(s.px[i], gfx::with_alpha(p, ((p >> 24) as f32 * cov) as u32));
        }
    }
    s.rounded_border(body, r, 1.0, rgba(255, 255, 255, 50));
    s
}
