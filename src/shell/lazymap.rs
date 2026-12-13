use crate::syscall::ENOMEM;
use crate::task::{self, Task};
use crate::vfs;

const ENODEV: i64 = -19;

pub(super) fn map(task: &mut Task, id: usize, path: &str, [at, len, prot, flags, offset]: [u64; 5]) -> Option<i64> {
    let node = vfs::with(|fs| fs.node(id)).flatten()?;
    if node.is_dir() {
        return Some(ENODEV);
    }
    let Some(object) = task::file_object(vfs::inode(id), node.len) else { return Some(ENOMEM) };
    Some(task.map_file_private(at, len, prot, flags, (object, offset), path).map_or_else(super::app::code, |b| b as i64))
}
