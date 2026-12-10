use crate::gfx::Surface;
use alloc::string::String;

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

pub fn load(path: &str, w: i32, h: i32, fill: bool) -> Result<Surface, String> {
    super::decoder::picture_now(path, w, h, fill)
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
