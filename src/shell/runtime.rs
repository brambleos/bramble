use alloc::format;
use alloc::string::String;

use crate::accounts::Account;
use crate::vfs;

pub const ROOT: &str = "/run/user";

pub fn dir(user: &Account) -> String {
    let path = format!("{ROOT}/{}", user.uid);
    vfs::with(|fs| {
        if fs.resolve(vfs::ROOT, &path).is_ok() {
            return;
        }
        if fs.resolve(vfs::ROOT, ROOT).is_err()
            && let Ok(id) = fs.mkdir_all(ROOT, 0, 0)
        {
            let _ = fs.set_mode(id, 0o755);
        }
        if let Ok(id) = fs.mkdir_all(&path, user.uid, user.gid) {
            let _ = fs.set_mode(id, 0o700);
        }
    });
    path
}
