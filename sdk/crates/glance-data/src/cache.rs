use std::fs;
use std::path::PathBuf;

use crate::config::home;

const DIR: &str = "Library/Caches/Glance";
const MAGIC: &str = "glance1";

fn path(name: &str) -> PathBuf {
    home().join(DIR).join(format!("{name}.json"))
}

pub fn save(name: &str, key: &str, at: i64, body: &str) {
    let p = path(name);
    if let Some(dir) = p.parent()
        && fs::create_dir_all(dir).is_err()
    {
        return;
    }
    let part = p.with_extension("json.new");
    if fs::write(&part, format!("{MAGIC}\t{key}\t{at}\n{body}")).is_ok() {
        let _ = fs::rename(&part, &p);
    }
}

pub fn load(name: &str, key: &str) -> Option<(i64, String)> {
    let text = fs::read_to_string(path(name)).ok()?;
    let (head, body) = text.split_once('\n')?;
    let mut f = head.split('\t');
    if f.next() != Some(MAGIC) || f.next() != Some(key) {
        return None;
    }
    Some((f.next()?.parse().ok()?, body.to_string()))
}
