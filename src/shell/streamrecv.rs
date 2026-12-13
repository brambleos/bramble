use super::files::{BLOCK, PIPE_SIZE, PipeEnd};
use crate::syscall::{EAGAIN, EFAULT};
use crate::task::Task;

const MSG_PEEK: u64 = 2;
const MSG_WAITALL: u64 = 0x100;

pub(super) fn before_read(task: &mut Task, read: &PipeEnd, at: u64, len: u64, flags: u64, nonblock: bool) -> Option<i64> {
    if flags & MSG_PEEK != 0 {
        return Some(match read.look(len as usize, nonblock) {
            Ok(data) if data.is_empty() || task.write(at, &data) => data.len() as i64,
            Ok(_) => EFAULT,
            Err(BLOCK) if nonblock => EAGAIN,
            Err(e) => e,
        });
    }
    if flags & MSG_WAITALL != 0 && !nonblock && !read.nonblock {
        let want = (len as usize).min(PIPE_SIZE);
        let (_, _, ended) = read.poll();
        if read.queued() < want && !ended {
            return Some(BLOCK);
        }
    }
    None
}
