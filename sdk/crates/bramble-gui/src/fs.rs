use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::CStr;

use crate::sys;

/// struct stat size in bytes, per arch. The kernel fills an arm64 stat
/// (128 bytes) or an x86_64 stat (144 bytes) buffer; st_size sits at
/// offset 48 on both, so the readers below work unchanged.
#[cfg(target_arch = "aarch64")]
const STAT_SIZE: usize = 128;
#[cfg(target_arch = "x86_64")]
const STAT_SIZE: usize = 144;

pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

fn with_cstr<R>(path: &str, f: impl FnOnce(&CStr) -> R) -> Option<R> {
    let mut bytes = Vec::with_capacity(path.len() + 1);
    bytes.extend_from_slice(path.as_bytes());
    bytes.push(0);
    let c = CStr::from_bytes_with_nul(&bytes).ok()?;
    Some(f(c))
}

pub fn read_file(path: &str, limit: usize) -> Result<Vec<u8>, String> {
    let fd = with_cstr(path, |c| sys::open(c, sys::O_RDONLY)).ok_or("bad path")?;
    if fd < 0 {
        return Err(error_text(fd));
    }
    let mut out = Vec::new();
    let mut buf = alloc::vec![0u8; 64 << 10];
    loop {
        let n = sys::read(fd as i32, &mut buf);
        if n < 0 {
            sys::close(fd as i32);
            return Err(error_text(n));
        }
        if n == 0 {
            break;
        }
        let take = (n as usize).min(limit.saturating_sub(out.len()));
        out.extend_from_slice(&buf[..take]);
        if out.len() >= limit {
            break;
        }
    }
    sys::close(fd as i32);
    Ok(out)
}

pub fn read_text(path: &str, limit: usize) -> Result<String, String> {
    let bytes = read_file(path, limit)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    let flags = sys::O_WRONLY | sys::O_CREAT | sys::O_TRUNC;
    let fd = with_cstr(path, |c| sys::open(c, flags)).ok_or("bad path")?;
    if fd < 0 {
        return Err(error_text(fd));
    }
    let mut at = 0;
    while at < data.len() {
        let n = sys::pwrite(fd as i32, &data[at..], at as u64);
        if n <= 0 {
            sys::close(fd as i32);
            return Err(error_text(n));
        }
        at += n as usize;
    }
    sys::fsync(fd as i32);
    sys::close(fd as i32);
    Ok(())
}

pub fn read_dir(path: &str) -> Result<Vec<Entry>, String> {
    let fd = with_cstr(path, |c| sys::open(c, sys::O_RDONLY | sys::O_DIRECTORY)).ok_or("bad path")?;
    if fd < 0 {
        return Err(error_text(fd));
    }
    let mut out = Vec::new();
    let mut buf = alloc::vec![0u8; 8 << 10];
    loop {
        let n = sys::getdents(fd as i32, &mut buf);
        if n < 0 {
            sys::close(fd as i32);
            return Err(error_text(n));
        }
        if n == 0 {
            break;
        }
        let mut at = 0;
        while at < n as usize {
            let rest = &buf[at..n as usize];
            if rest.len() < 19 {
                break;
            }
            let ino = u64::from_le_bytes(rest[..8].try_into().unwrap());
            let reclen = u16::from_le_bytes([rest[16], rest[17]]) as usize;
            let kind = rest[18];
            let name_end = rest[19..].iter().position(|&b| b == 0).map_or(rest.len() - 19, |i| i);
            let name = String::from_utf8_lossy(&rest[19..19 + name_end]).into_owned();
            if name != "." && name != ".." && !name.is_empty() {
                let full = join(path, &name);
                let size = with_cstr(&full, |c| {
                    let mut st = [0u8; STAT_SIZE];
                    if sys::stat(c, &mut st) == 0 { u64::from_le_bytes(st[48..56].try_into().unwrap()) } else { 0 }
                })
                .unwrap_or(0);
                let _ = ino;
                out.push(Entry { name, dir: kind == 4, size });
            }
            if reclen == 0 {
                break;
            }
            at += reclen;
        }
    }
    sys::close(fd as i32);
    Ok(out)
}

pub fn exists(path: &str) -> bool {
    with_cstr(path, |c| {
        let mut st = [0u8; STAT_SIZE];
        sys::stat(c, &mut st) == 0
    })
    .unwrap_or(false)
}

pub fn size_of(path: &str) -> Option<u64> {
    with_cstr(path, |c| {
        let mut st = [0u8; STAT_SIZE];
        (sys::stat(c, &mut st) == 0).then(|| u64::from_le_bytes(st[48..56].try_into().unwrap()))
    })
    .flatten()
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir == "/" {
        format!("/{name}")
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

pub fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

pub fn dir_name(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some((dir, _)) => {
            if dir.is_empty() {
                "/"
            } else {
                dir
            }
        }
        None => ".",
    }
}

pub fn error_text(code: i64) -> String {
    let text = match code {
        sys::ENOENT => "No such file or directory",
        sys::EACCES => "Permission denied",
        sys::EISDIR => "Is a directory",
        sys::ENOTDIR => "Not a directory",
        sys::EEXIST => "File exists",
        sys::ENOSPC => "No space left",
        sys::EIO => "Input/output error",
        sys::ENOMEM => "Out of memory",
        sys::EBADF => "Bad file descriptor",
        sys::ENOTEMPTY => "Directory not empty",
        sys::EINVAL => "Invalid argument",
        sys::EPIPE => "Broken pipe",
        sys::ENOSYS => "Not supported",
        _ => return format!("error {code}"),
    };
    String::from(text)
}
