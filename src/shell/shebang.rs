use crate::vfs;
use alloc::string::String;
use alloc::vec::Vec;

pub(super) fn runnable(path: &str) -> bool {
    let mut head = [0u8; 4];
    vfs::with(|fs| fs.resolve(vfs::ROOT, path).ok().and_then(|id| fs.read_at(id, 0, &mut head).ok())).flatten() == Some(4) && &head == b"\x7fELF"
}

pub(super) fn split(file: &[u8], path: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    let rest = file.strip_prefix(b"#!")?;
    let line = String::from_utf8_lossy(rest.split(|&b| b == b'\n').next().unwrap_or(&[])).into_owned();
    let line = line.trim();
    let (interp, arg) = line.split_once([' ', '\t']).map_or((line, ""), |(a, b)| (a, b.trim()));
    if interp.is_empty() {
        return None;
    }
    let mut next = alloc::vec![String::from(interp)];
    if !arg.is_empty() {
        next.push(String::from(arg));
    }
    next.push(String::from(path));
    next.extend(args.iter().skip(1).cloned());
    Some((String::from(interp), next))
}
