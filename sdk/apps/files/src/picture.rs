use crate::gfx::Surface;

const MAX_FILE: u64 = 48 << 20;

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
    let md = std::fs::metadata(path).map_err(|e| crate::vfs::Error::from(e).text().to_string())?;
    if md.is_dir() {
        return Err("it is a folder".to_string());
    }
    if md.len() > MAX_FILE {
        return Err(format!("it is larger than {}", crate::vfs::human(MAX_FILE)));
    }
    std::fs::read(path).map_err(|e| crate::vfs::Error::from(e).text().to_string())
}

pub fn load(path: &str, w: i32, h: i32, fill: bool) -> Result<Surface, String> {
    let data = read_file(path)?;
    crate::decoder::picture_now(&data, w, h, fill)
}

pub fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
