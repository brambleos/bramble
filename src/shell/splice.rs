use alloc::vec::Vec;

use super::commands::{Ctx, Out};
use super::files::{self, BLOCK, Desc, Table};
use super::sock;
use crate::syscall::{self, EBADF, EFAULT, EINVAL};
use crate::task::Task;
use crate::vfs::{self, Error, Kind};

const SPLICE_F_NONBLOCK: u64 = 2;
const SPLICE_FLAGS: u64 = 0xf;
const CHUNK: u64 = 1 << 20;
const NET_CHUNK: u64 = 64 << 10;
const IOVEC: u64 = 16;
const IOV_MAX: u64 = 1024;
const RWF_HIPRI: u64 = 1;
const RWF_DSYNC: u64 = 2;
const RWF_SYNC: u64 = 4;

pub fn wants_sync(flags: u64) -> bool {
    flags & (RWF_DSYNC | RWF_SYNC) != 0
}

fn read_offset(task: &Task, ptr: u64) -> Result<Option<u64>, i64> {
    if ptr == 0 {
        return Ok(None);
    }
    let raw = task.read(ptr, 8).ok_or(EFAULT)?;
    let at = i64::from_le_bytes(raw[..8].try_into().unwrap());
    if at < 0 { Err(EINVAL) } else { Ok(Some(at as u64)) }
}

fn put(ctx: &mut Ctx, out: &mut Out, table: &mut Table, fd: u64, data: &[u8], at: Option<u64>, nonblock: bool) -> i64 {
    let Some(desc) = table.desc(fd) else { return EBADF };
    if matches!(&*desc.borrow(), Desc::Socket(_)) {
        let mut retry = table.retry_until.take();
        let n = sock::send_buffer(table, fd, data, &mut retry);
        table.retry_until = if n == BLOCK { retry } else { None };
        return n;
    }
    if matches!(&*desc.borrow(), Desc::Terminal) {
        return if ctx.emit(out, data) { data.len() as i64 } else { syscall::EPIPE };
    }
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Pipe(end) => end.push(data, nonblock),
        Desc::File(f) if !f.writable => EBADF,
        Desc::File(f) if f.append => EINVAL,
        Desc::File(f) => {
            let mut claim = at.is_none().then(|| f.pos.claim());
            let pos = at.or(claim.as_ref().map(|c| c.at())).unwrap_or(0);
            match vfs::with(|fs| fs.write_at(f.id, pos, data)).unwrap_or(Err(Error::NotFound)) {
                Ok(()) => {
                    if let Some(c) = claim.as_mut() {
                        c.set(pos + data.len() as u64);
                    }
                    data.len() as i64
                }
                Err(e) => files::code(e),
            }
        }
        Desc::Pidfd(_) => EBADF,
        Desc::Pty(p) => match p.write(data) {
            Ok(n) => n as i64,
            Err(e) if e == syscall::EAGAIN && !p.nonblock && !nonblock => BLOCK,
            Err(e) => e,
        },
        Desc::Device(dv) => dv.write(data.len()),
        Desc::Tun(t) => crate::net::tun::write(t.token, data).map_or(syscall::EINVAL, |n| n as i64),
        Desc::Socket(_) | Desc::Terminal | Desc::Proc(_) | Desc::Event(_) | Desc::Shm(_) | Desc::Sound(_) => EINVAL,
    }
}

fn room(table: &Table, fd: u64) -> u64 {
    match table.desc(fd).as_deref().map(|d| match &*d.borrow() {
        Desc::Pipe(end) => end.room() as u64,
        Desc::Socket(_) => NET_CHUNK,
        _ => CHUNK,
    }) {
        Some(n) => n,
        None => CHUNK,
    }
}

fn file_source(table: &Table, fd: u64) -> Result<(files::File, u64), i64> {
    let file = table.get(fd).ok_or(EINVAL)?;
    if !file.readable {
        return Err(EBADF);
    }
    let node = vfs::with(|fs| fs.node(file.id)).flatten().ok_or(syscall::ENOENT)?;
    if node.kind != Kind::File {
        return Err(EINVAL);
    }
    Ok((file, node.len))
}

fn read_file(id: usize, at: u64, max: u64) -> Result<Vec<u8>, i64> {
    let mut data = Vec::new();
    if data.try_reserve(max as usize).is_err() {
        return Err(syscall::ENOMEM);
    }
    data.resize(max as usize, 0);
    let n = vfs::with(|fs| fs.read_at(id, at, &mut data)).unwrap_or(Err(Error::NotFound)).map_err(files::code)?;
    data.truncate(n);
    if n > 0 {
        vfs::note(id, crate::notify::IN_ACCESS);
    }
    Ok(data)
}

fn advance(task: &mut Task, table: &mut Table, fd: u64, ptr: u64, at: u64) -> i64 {
    if ptr != 0 {
        return if task.write(ptr, &at.to_le_bytes()) { 0 } else { EFAULT };
    }
    if let Some(f) = table.get(fd) {
        f.pos.put(at);
    }
    0
}

#[allow(clippy::too_many_arguments)]
pub fn sendfile(ctx: &mut Ctx, out: &mut Out, task: &mut Task, table: &mut Table, out_fd: u64, in_fd: u64, offset: u64, count: u64) -> i64 {
    let (Some(src), Some(_)) = (table.desc(in_fd), table.desc(out_fd)) else { return EBADF };
    let device = match &*src.borrow() {
        Desc::Device(d) => Some(*d),
        Desc::File(_) => None,
        _ => return EINVAL,
    };
    let start = match read_offset(task, offset) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if (count as i64) < 0 {
        return EINVAL;
    }
    if count == 0 {
        return 0;
    }
    let want = count.min(room(table, out_fd)).min(CHUNK);
    if want == 0 {
        return put(ctx, out, table, out_fd, &[], None, false);
    }
    if let Some(d) = device {
        let data = d.read(want as usize);
        return put(ctx, out, table, out_fd, &data, None, false);
    }
    let (file, _) = match file_source(table, in_fd) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let from = start.unwrap_or(file.pos.get());
    let data = match read_file(file.id, from, want) {
        Ok(d) => d,
        Err(e) => return e,
    };
    if data.is_empty() {
        return 0;
    }
    let n = put(ctx, out, table, out_fd, &data, None, false);
    if n > 0 {
        let r = advance(task, table, in_fd, offset, from + n as u64);
        if r < 0 {
            return r;
        }
    }
    n
}

#[allow(clippy::too_many_arguments)]
pub fn splice(ctx: &mut Ctx, out: &mut Out, task: &mut Task, table: &mut Table, fd_in: u64, off_in: u64, fd_out: u64, off_out: u64, len: u64, flags: u64) -> i64 {
    if flags & !SPLICE_FLAGS != 0 {
        return EINVAL;
    }
    let (Some(a), Some(b)) = (table.desc(fd_in), table.desc(fd_out)) else { return EBADF };
    let (in_pipe, out_pipe) = (matches!(&*a.borrow(), Desc::Pipe(_)), matches!(&*b.borrow(), Desc::Pipe(_)));
    if !in_pipe && !out_pipe {
        return EINVAL;
    }
    if (in_pipe && off_in != 0) || (out_pipe && off_out != 0) {
        return syscall::ESPIPE;
    }
    let nonblock = flags & SPLICE_F_NONBLOCK != 0;
    if !out_pipe {
        return pipe_to_other(ctx, out, task, table, &a, fd_out, off_out, len, nonblock);
    }
    if !in_pipe {
        return other_to_pipe(task, table, &b, fd_in, off_in, len, nonblock);
    }
    let (Desc::Pipe(src), Desc::Pipe(dst)) = (&*a.borrow(), &*b.borrow()) else { return EINVAL };
    {
        if src.same(dst) {
            return EINVAL;
        }
        if src.is_write() || !dst.is_write() {
            return EBADF;
        }
        if len == 0 {
            return 0;
        }
        let space = dst.room();
        if space == 0 {
            return dst.push(&[], nonblock);
        }
        let data = match src.peek(len.min(space as u64) as usize, nonblock) {
            Ok(d) => d,
            Err(e) => return e,
        };
        if data.is_empty() {
            return 0;
        }
        let n = dst.push(&data, nonblock);
        if n > 0 {
            src.drain(n as usize);
        }
        n
    }
}

#[allow(clippy::too_many_arguments)]
fn pipe_to_other(ctx: &mut Ctx, out: &mut Out, task: &mut Task, table: &mut Table, src: &alloc::rc::Rc<core::cell::RefCell<Desc>>, fd_out: u64, off_out: u64, len: u64, nonblock: bool) -> i64 {
    let at = match read_offset(task, off_out) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if let Some(f) = table.get(fd_out)
        && (!f.writable || f.append)
    {
        return if f.writable { EINVAL } else { EBADF };
    }
    if len == 0 {
        return 0;
    }
    let data = match &*src.borrow() {
        Desc::Pipe(end) if end.is_write() => return EBADF,
        Desc::Pipe(end) => match end.peek(len.min(room(table, fd_out)).min(CHUNK) as usize, nonblock) {
            Ok(d) => d,
            Err(e) => return e,
        },
        _ => return EINVAL,
    };
    if data.is_empty() {
        return 0;
    }
    let n = put(ctx, out, table, fd_out, &data, at, nonblock);
    if n > 0 {
        if let Desc::Pipe(end) = &*src.borrow() {
            end.drain(n as usize);
        }
        if let Some(at) = at
            && !task.write(off_out, &(at + n as u64).to_le_bytes())
        {
            return EFAULT;
        }
    }
    n
}

fn other_to_pipe(task: &mut Task, table: &mut Table, dst: &alloc::rc::Rc<core::cell::RefCell<Desc>>, fd_in: u64, off_in: u64, len: u64, nonblock: bool) -> i64 {
    let at = match read_offset(task, off_in) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let space = match &*dst.borrow() {
        Desc::Pipe(end) if !end.is_write() => return EBADF,
        Desc::Pipe(end) => end.room() as u64,
        _ => return EINVAL,
    };
    if len == 0 {
        return 0;
    }
    if space == 0 {
        return match &*dst.borrow() {
            Desc::Pipe(end) => end.push(&[], nonblock),
            _ => EINVAL,
        };
    }
    let want = len.min(space).min(CHUNK);
    let Some(src) = table.desc(fd_in) else { return EBADF };
    let mut file = None;
    let socket = matches!(&*src.borrow(), Desc::Socket(_));
    let got = if socket {
        let mut retry = table.retry_until.take();
        let r = sock::recv_buffer(table, fd_in, want, &mut retry);
        table.retry_until = if r == Err(BLOCK) { retry } else { None };
        r
    } else {
        match &*src.borrow() {
            Desc::File(_) => match file_source(table, fd_in) {
                Ok((f, _)) => {
                    let from = at.unwrap_or(f.pos.get());
                    file = Some(from);
                    read_file(f.id, from, want)
                }
                Err(e) => Err(e),
            },
            Desc::Device(d) => Ok(d.read(want as usize)),
            Desc::Pty(p) => match p.read(want as usize) {
                Err(e) if e == syscall::EAGAIN && !p.nonblock && !nonblock => Err(BLOCK),
                r => r,
            },
            _ => Err(EINVAL),
        }
    };
    let data = match got {
        Ok(d) => d,
        Err(e) => return e,
    };
    if data.is_empty() {
        return 0;
    }
    let n = match &*dst.borrow() {
        Desc::Pipe(end) => end.push(&data, nonblock),
        _ => EINVAL,
    };
    if n > 0
        && let Some(from) = file
    {
        let r = advance(task, table, fd_in, off_in, from + n as u64);
        if r < 0 {
            return r;
        }
    }
    n
}

pub fn tee(table: &Table, fd_in: u64, fd_out: u64, len: u64, flags: u64) -> i64 {
    if flags & !SPLICE_FLAGS != 0 {
        return EINVAL;
    }
    let (Some(a), Some(b)) = (table.desc(fd_in), table.desc(fd_out)) else { return EBADF };
    let (Desc::Pipe(src), Desc::Pipe(dst)) = (&*a.borrow(), &*b.borrow()) else { return EINVAL };
    if src.same(dst) {
        return EINVAL;
    }
    if src.is_write() || !dst.is_write() {
        return EBADF;
    }
    if len == 0 {
        return 0;
    }
    let nonblock = flags & SPLICE_F_NONBLOCK != 0;
    let space = dst.room();
    if space == 0 {
        return dst.push(&[], nonblock);
    }
    match src.peek(len.min(space as u64) as usize, nonblock) {
        Ok(d) if d.is_empty() => 0,
        Ok(d) => dst.push(&d, nonblock),
        Err(e) => e,
    }
}

fn vector(task: &Task, iov: u64, count: u64) -> Result<Vec<(u64, u64)>, i64> {
    if count > IOV_MAX {
        return Err(EINVAL);
    }
    let raw = task.read(iov, count * IOVEC).ok_or(EFAULT)?;
    Ok(raw.chunks(IOVEC as usize).map(|c| (u64::from_le_bytes(c[..8].try_into().unwrap()), u64::from_le_bytes(c[8..].try_into().unwrap()))).filter(|v| v.1 > 0).collect())
}

pub fn vmsplice(task: &mut Task, table: &Table, fd: u64, iov: u64, count: u64, flags: u64) -> i64 {
    if flags & !SPLICE_FLAGS != 0 {
        return EINVAL;
    }
    let Some(desc) = table.desc(fd) else { return EBADF };
    let d = desc.borrow();
    let Desc::Pipe(end) = &*d else { return EBADF };
    let parts = match vector(task, iov, count) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let total: u64 = parts.iter().map(|p| p.1).sum();
    if total == 0 {
        return 0;
    }
    let nonblock = flags & SPLICE_F_NONBLOCK != 0;
    if end.is_write() {
        let space = end.room() as u64;
        if space == 0 {
            return end.push(&[], nonblock);
        }
        let mut data = Vec::new();
        for (at, len) in parts {
            let take = len.min(space - data.len() as u64);
            if take == 0 {
                break;
            }
            let Some(part) = task.read(at, take) else { return if data.is_empty() { EFAULT } else { end.push(&data, nonblock) } };
            data.extend_from_slice(&part);
        }
        return end.push(&data, nonblock);
    }
    let data = match end.peek(total.min(CHUNK) as usize, nonblock) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let mut done = 0usize;
    for (at, len) in parts {
        if done >= data.len() {
            break;
        }
        let n = (len as usize).min(data.len() - done);
        if !task.write(at, &data[done..done + n]) {
            break;
        }
        done += n;
    }
    end.drain(done);
    if done == 0 && !data.is_empty() { EFAULT } else { done as i64 }
}

#[allow(clippy::too_many_arguments)]
pub fn preadv(ctx: &mut Ctx, task: &mut Task, table: &mut Table, fd: u64, iov: u64, count: u64, offset: u64, flags: u64, two: bool) -> i64 {
    if !table.is_open(fd) {
        return EBADF;
    }
    let parts = match vector(task, iov, count) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if flags & !(RWF_HIPRI | RWF_DSYNC | RWF_SYNC) != 0 {
        return syscall::EOPNOTSUPP;
    }
    let current = two && offset as i64 == -1;
    if !current && (offset as i64) < 0 {
        return EINVAL;
    }
    if !current && table.get(fd).is_none() {
        return syscall::ESPIPE;
    }
    let mut total = 0u64;
    for (at, len) in parts {
        let n = if current { files::read(ctx, task, table, fd, at, len) } else { files::pread(task, table, fd, at, len, offset + total) };
        if n < 0 || n == BLOCK {
            return if total == 0 { n } else { total as i64 };
        }
        total += n as u64;
        if (n as u64) < len {
            break;
        }
    }
    total as i64
}

#[allow(clippy::too_many_arguments)]
pub fn pwritev(ctx: &mut Ctx, task: &mut Task, out: &mut Out, table: &mut Table, fd: u64, iov: u64, count: u64, offset: u64, flags: u64, two: bool) -> i64 {
    if !table.is_open(fd) {
        return EBADF;
    }
    let parts = match vector(task, iov, count) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if flags & !(RWF_HIPRI | RWF_DSYNC | RWF_SYNC) != 0 {
        return syscall::EOPNOTSUPP;
    }
    let current = two && offset as i64 == -1;
    if !current && (offset as i64) < 0 {
        return EINVAL;
    }
    if !current && table.get(fd).is_none() {
        return syscall::ESPIPE;
    }
    let mut total = 0u64;
    for (at, len) in parts {
        let n = if current { files::write(ctx, task, out, table, fd, at, len) } else { files::pwrite(task, table, fd, at, len, offset + total) };
        if n < 0 || n == BLOCK {
            return if total == 0 { n } else { total as i64 };
        }
        total += n as u64;
        if (n as u64) < len {
            break;
        }
    }
    total as i64
}
