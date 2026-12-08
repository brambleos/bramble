use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::gfx::{Surface, image};
use crate::vfs;

const MAX_FILE: u64 = 48 << 20;
const MAX_FOUND: usize = 40;

pub fn is_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".gif"].iter().any(|e| lower.ends_with(e)) && !name.starts_with("._")
}

pub fn is_text(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    matches!(
        ext,
        "txt" | "md" | "log" | "conf" | "cfg" | "ini" | "toml" | "json" | "csv" | "xml" | "html" | "htm" | "css" | "js" | "rs" | "c" | "h" | "py" | "sh" | "yaml" | "yml"
    ) || !lower.contains('.')
}

pub fn read_file(path: &str) -> Result<Vec<u8>, String> {
    vfs::with(|fs| {
        let id = fs.resolve(vfs::ROOT, path).map_err(|e| e.text().to_string())?;
        let n = fs.node(id).ok_or_else(|| "it is gone".to_string())?;
        if n.is_dir() {
            return Err("it is a folder".to_string());
        }
        if n.len > MAX_FILE {
            return Err(format!("it is larger than {}", vfs::human(MAX_FILE)));
        }
        fs.read(id).map_err(|e| e.text().to_string())
    })
    .unwrap_or_else(|| Err("the disk is busy".to_string()))
}

pub fn load(path: &str, w: i32, h: i32, fill: bool) -> Result<Surface, String> {
    let data = read_file(path)?;
    decode(&data, w, h, fill)
}

fn decode(data: &[u8], w: i32, h: i32, fill: bool) -> Result<Surface, String> {
    let (w, h) = (w.max(1) as u64, h.max(1) as u64);
    let (_, sw, sh) = image::probe(data).ok_or_else(|| "Bramble can open PNG, JPEG, BMP and GIF pictures.".to_string())?;
    let (sw, sh) = (sw as u64, sh as u64);
    let by_height = (sw * h > sh * w) == fill;
    let (ww, wh) = if by_height { ((sw * h).div_ceil(sh), h) } else { (w, (sh * w).div_ceil(sw)) };
    let (ww, wh) = (ww.clamp(1, sw), wh.clamp(1, sh));
    let img = image::decode(data, ww as u32, wh as u32).map_err(|e| format!("The picture couldn't be read ({e})."))?;
    let out = if fill { image::resize_fill(&img, w as u32, h as u32) } else { image::resize_fit(&img, w as u32, h as u32) };
    Ok(Surface { w: out.w as i32, h: out.h as i32, px: out.px })
}

pub fn find(home: &str) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for d in ["Pictures", "Desktop", "Downloads"] {
        dirs.push(format!("{}/{d}", home.trim_end_matches('/')));
    }
    let volumes = vfs::with(|fs| fs.volumes()).unwrap_or_default();
    for v in volumes.iter().filter(|v| !v.system) {
        dirs.push(v.path.clone());
        dirs.push(format!("{}/Pictures", v.path));
        dirs.push(format!("{}/Wallpapers", v.path));
        let dcim = format!("{}/DCIM", v.path);
        let subs = vfs::with(|fs| {
            let Ok(id) = fs.resolve(vfs::ROOT, &dcim) else { return Vec::new() };
            fs.children(id)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|c| fs.node(c))
                .filter(|n| n.is_dir())
                .map(|n| format!("{dcim}/{}", n.name))
                .take(8)
                .collect()
        })
        .unwrap_or_default();
        dirs.extend(subs);
    }
    let mut out = Vec::new();
    for d in dirs {
        let found = vfs::with(|fs| {
            let Ok(id) = fs.resolve(vfs::ROOT, &d) else { return Vec::new() };
            let mut v: Vec<String> = fs
                .children(id)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|c| fs.node(c))
                .filter(|n| !n.is_dir() && n.len > 0 && n.len <= MAX_FILE && is_image(&n.name))
                .map(|n| format!("{d}/{}", n.name))
                .collect();
            v.sort();
            v
        })
        .unwrap_or_default();
        for p in found {
            if !out.contains(&p) {
                out.push(p);
            }
            if out.len() >= MAX_FOUND {
                return out;
            }
        }
    }
    out
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
