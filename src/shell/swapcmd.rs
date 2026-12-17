use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use core::fmt::Write as _;

use super::admin::{self, Local};
use super::commands::{Ctx, Out, opts, usage_error};
use super::files::{self, Table};
use crate::fs::part::{self, PartKind};
use crate::swap::{self, PAGE};
use crate::syscall::{EBUSY, EFAULT, EINVAL, ENOENT, ENOMEM, EPERM};
use crate::task::Task;
use crate::vfs::{self, Error};
use crate::{block, power, println};

const CAP_SYS_ADMIN: u32 = 21;
const ENODEV: i64 = -19;
const SWAP_FLAG_PREFER: u64 = 0x8000;
const SWAP_FLAG_PRIO_MASK: u64 = 0x7fff;
const FILL: usize = 1 << 16;

type Failed = (i64, String);

enum Target {
    File(usize, String),
    Device(block::Handle, u64, u64, String, bool),
}

fn absolute(cwd: &str, path: &str) -> String {
    if path.starts_with('/') {
        String::from(path)
    } else {
        format!("{}/{path}", cwd.trim_end_matches('/'))
    }
}

fn target(path: &str) -> Result<Target, Failed> {
    if let Some((info, index)) = admin::find_block(path) {
        let dev = block::open(info.id).ok_or((ENODEV, String::from("no such device")))?;
        let mounted = vfs::with(|v| v.block_in_use(info.id)).unwrap_or(true);
        return match index {
            None => Ok(Target::Device(dev, 0, info.blocks, format!("/dev/{}", info.name), mounted)),
            Some(n) => {
                let p = part::scan(&dev).into_iter().find(|p| p.index == n).ok_or((ENODEV, String::from("no such partition")))?;
                let holds_files = matches!(p.kind, PartKind::Fat | PartKind::Exfat | PartKind::Ext | PartKind::Ntfs | PartKind::Efi);
                Ok(Target::Device(dev, p.start, p.blocks, format!("/dev/{}p{n}", info.name), mounted && holds_files))
            }
        };
    }
    let found = vfs::with(|v| v.resolve(vfs::ROOT, path).map(|id| (id, v.path(id)))).unwrap_or(Err(Error::Busy));
    match found {
        Ok((id, name)) => Ok(Target::File(id, name)),
        Err(e) => Err((files::code(e), String::from(e.text()))),
    }
}

fn place_error(e: Error) -> Failed {
    let why = match e {
        Error::Unsupported => if cfg!(feature = "wyse") { "swap files need a disk with FAT, exFAT, ext4 or the store on the disk, and no holes; make them with mkswap -s" } else { "swap files need a disk with FAT, exFAT, ext4 or the card's store, and no holes; make them with mkswap -s" },
        e => e.text(),
    };
    (if e == Error::Unsupported { EINVAL } else { files::code(e) }, String::from(why))
}

fn turn_on(path: &str, priority: Option<i32>) -> Result<(String, u64), Failed> {
    let area = match target(path)? {
        Target::Device(_, _, _, name, true) => return Err((EBUSY, format!("{name} holds a mounted volume"))),
        Target::Device(dev, start, blocks, name, false) => swap::open_partition(name, dev, start, blocks).map_err(|why| (EINVAL, why))?,
        Target::File(id, name) => {
            let (dev, ext, _) = vfs::with(|v| v.swap_extents(id)).unwrap_or(Err(Error::Busy)).map_err(place_error)?;
            swap::open_file(name, dev, &ext, Some(id), false).map_err(|why| (EINVAL, why))?
        }
    };
    let name = area.name.clone();
    let pages = swap::on(area, priority).map_err(|why| (EBUSY, why))?;
    Ok((name, pages))
}

fn turn_off(path: &str) -> Result<String, Failed> {
    let on = swap::list();
    let name = if on.iter().any(|a| a.name == path) {
        String::from(path)
    } else {
        match target(path)? {
            Target::Device(_, _, _, name, _) | Target::File(_, name) => name,
        }
    };
    if !on.iter().any(|a| a.name == name) {
        return Err((EINVAL, String::from("it is not a swap area that is on")));
    }
    swap::off(&name).map_err(|why| (ENOMEM, why))?;
    Ok(name)
}

fn make(path: &str, size: Option<u64>, label: &str, force: bool, uid: u32, gid: u32) -> Result<u64, Failed> {
    match target(path) {
        Ok(Target::Device(_, _, _, name, true)) if !force => Err((EBUSY, format!("{name} holds a mounted volume; -f writes over it anyway"))),
        Ok(Target::Device(dev, start, blocks, name, _)) => {
            if swap::list().iter().any(|a| a.name == name) {
                return Err((EBUSY, String::from("it is on; turn it off first")));
            }
            let pages = blocks * dev.info.block_size as u64 / PAGE;
            if pages < swap::MIN_PAGES {
                return Err((EINVAL, String::from("the area is too small")));
            }
            dev.write(start, &swap::header(pages, label)).map_err(|e| (EINVAL, String::from(e.text())))?;
            let _ = dev.flush();
            Ok(pages)
        }
        Ok(Target::File(id, _)) if size.is_none() => {
            if swap::holds(id) {
                return Err((EBUSY, String::from("it is on; turn it off first")));
            }
            let len = vfs::with(|v| v.node(id).map(|n| n.len)).flatten().ok_or((ENOENT, String::from("it is gone")))?;
            sign(id, len / PAGE, label)
        }
        Ok(Target::File(id, _)) => {
            if swap::holds(id) {
                return Err((EBUSY, String::from("it is on; turn it off first")));
            }
            fill(id, size.unwrap_or(0), label)
        }
        Err((e, _)) if e == ENOENT && size.is_some() => {
            let id = vfs::with(|v| v.split(vfs::ROOT, path).and_then(|(parent, name)| v.create(parent, name, false, uid, gid))).unwrap_or(Err(Error::Busy)).map_err(|e| (files::code(e), String::from(e.text())))?;
            let _ = vfs::with(|v| v.set_mode(id, 0o600));
            fill(id, size.unwrap_or(0), label)
        }
        Err(e) => Err(e),
    }
}

fn fill(id: usize, size: u64, label: &str) -> Result<u64, Failed> {
    let pages = size / PAGE;
    if pages < swap::MIN_PAGES {
        return Err((EINVAL, String::from("the size is too small")));
    }
    let zeros = vec![0u8; FILL];
    let total = pages * PAGE;
    let r = vfs::with(|v| {
        v.truncate(id, 0)?;
        let mut at = 0;
        while at < total {
            let n = (total - at).min(FILL as u64) as usize;
            v.write_at(id, at, &zeros[..n])?;
            at += n as u64;
            power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
        Ok(())
    });
    r.unwrap_or(Err(Error::Busy)).map_err(|e: Error| (files::code(e), String::from(e.text())))?;
    sign(id, pages, label)
}

fn sign(id: usize, pages: u64, label: &str) -> Result<u64, Failed> {
    if pages < swap::MIN_PAGES {
        return Err((EINVAL, String::from("the file is too small; give a size with -s")));
    }
    let head = swap::header(pages, label);
    vfs::with(|v| v.write_at(id, 0, &head).and_then(|_| v.flush(id))).unwrap_or(Err(Error::Busy)).map_err(|e| (files::code(e), String::from(e.text())))?;
    Ok(pages)
}

fn table_text() -> String {
    swap::proc_swaps()
}

fn summary() -> String {
    let (total, free) = swap::totals();
    format!("total: {} 1K-blocks allocated, {} used, {} available\n", total / 1024, (total - free) / 1024, free / 1024)
}

fn listing() -> String {
    let all = swap::list();
    let width = all.iter().map(|a| a.name.len()).max().unwrap_or(0).max(6);
    let mut s = String::new();
    let _ = writeln!(s, "{:<width$} {:>10} {:>10} {:>10} {:>8} {:>8}", "Device", "1K-blocks", "Used", "Avail", "Capacity", "Priority");
    let pct = |used: u64, size: u64| (used * 100).checked_div(size).unwrap_or(0);
    for a in &all {
        let state = if a.failed { " failed" } else { "" };
        let _ = writeln!(s, "{:<width$} {:>10} {:>10} {:>10} {:>7}% {:>8}{state}", a.name, a.size / 1024, a.used / 1024, (a.size - a.used) / 1024, pct(a.used, a.size), a.priority);
    }
    if all.len() > 1 {
        let (size, used) = all.iter().fold((0, 0), |(t, u), a| (t + a.size, u + a.used));
        let _ = writeln!(s, "{:<width$} {:>10} {:>10} {:>10} {:>7}%", "Total", size / 1024, used / 1024, (size - used) / 1024, pct(used, size));
    }
    s
}

fn root(ctx: &Ctx, cmd: &str) -> bool {
    if ctx.user.is_admin() {
        return true;
    }
    println!("{cmd}: only root can do this");
    false
}

pub fn swapon(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("swapon", a, "as", "p") else { return 1 };
    if o.has('s') || (o.ops.is_empty() && !o.has('a')) {
        ctx.emit(out, table_text().as_bytes());
        return 0;
    }
    if !root(ctx, "swapon") {
        return 1;
    }
    let priority = match o.get('p').map(|p| p.parse::<i32>()) {
        None => None,
        Some(Ok(p)) if (0..=SWAP_FLAG_PRIO_MASK as i32).contains(&p) => Some(p),
        Some(_) => {
            usage_error("swapon", "the priority must be 0 to 32767");
            return 1;
        }
    };
    if o.has('a') {
        swap::boot();
    }
    let mut status = 0;
    for op in &o.ops {
        match turn_on(&absolute(ctx.cwd, op), priority) {
            Ok((name, pages)) => println!("swapon: {name}: on, {}", vfs::human((pages - 1) * PAGE)),
            Err((_, why)) => {
                println!("swapon: {op}: {why}");
                status = 1;
            }
        }
    }
    status
}

pub fn swapoff(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("swapoff", a, "a", "") else { return 1 };
    if o.ops.is_empty() && !o.has('a') {
        usage_error("swapoff", "name a swap file or device, or give -a");
        return 1;
    }
    if !root(ctx, "swapoff") {
        return 1;
    }
    let names: alloc::vec::Vec<String> = if o.has('a') { swap::list().into_iter().map(|a| a.name).collect() } else { o.ops.iter().map(|op| absolute(ctx.cwd, op)).collect() };
    let mut status = 0;
    for (i, name) in names.iter().enumerate() {
        let shown = if o.has('a') { name } else { &o.ops[i] };
        match turn_off(name) {
            Ok(n) => println!("swapoff: {n}: off"),
            Err((_, why)) => {
                println!("swapoff: {shown}: {why}");
                status = 1;
            }
        }
    }
    status
}

pub fn swapctl(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("swapctl", a, "ls", "") else { return 1 };
    match o.ops.as_slice() {
        [] if o.has('s') => {
            ctx.emit(out, summary().as_bytes());
            0
        }
        [] => {
            ctx.emit(out, listing().as_bytes());
            0
        }
        [d] if d == "default" => {
            let s = swap::setting();
            ctx.emit(out, format!("{}\n", swap::setting_text(s)).as_bytes());
            0
        }
        [d, value] if d == "default" => {
            if !root(ctx, "swapctl") {
                return 1;
            }
            let Some(s) = swap::parse_setting(value) else {
                usage_error("swapctl", "the default is auto, off or a size of at least 64M");
                return 1;
            };
            let text = format!("{}\n", swap::setting_text(s));
            match vfs::with(|v| if v.can_save() { v.save(swap::CONF, text.as_bytes()) } else { Err(Error::ReadOnly) }) {
                Some(Ok(())) => {
                    if cfg!(feature = "wyse") {
                        println!("swapctl: the disk's swap file is {} from the next start", swap::setting_text(s));
                    } else {
                        println!("swapctl: the card's swap file is {} from the next start", swap::setting_text(s));
                    }
                    0
                }
                Some(Err(e)) => {
                    println!("swapctl: the setting was not saved: {}", e.text());
                    1
                }
                None => 1,
            }
        }
        _ => {
            usage_error("swapctl", "unknown operation");
            1
        }
    }
}

pub fn mkswap(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, _: &mut Out) -> i32 {
    let Some(o) = opts("mkswap", a, "f", "sL") else { return 1 };
    let [op] = o.ops.as_slice() else {
        usage_error("mkswap", "name one file or device");
        return 1;
    };
    if !root(ctx, "mkswap") {
        return 1;
    }
    let size = match o.get('s').map(swap::parse_size) {
        None => None,
        Some(Some(b)) => Some(b),
        Some(None) => {
            usage_error("mkswap", "the size is a number with K, M or G after it");
            return 1;
        }
    };
    let (uid, gid) = ctx.ids();
    let label = o.get('L').unwrap_or("").to_string();
    match make(&absolute(ctx.cwd, op), size, &label, o.has('f'), uid, gid) {
        Ok(pages) => {
            println!("mkswap: {op}: swap space of {} ({} pages)", vfs::human((pages - 1) * PAGE), pages - 1);
            0
        }
        Err((_, why)) => {
            println!("mkswap: {op}: {why}");
            1
        }
    }
}

pub fn swapon_call(task: &Task, table: &Table, local: &Local, path: u64, flags: u64) -> i64 {
    if !admin::capable(local, table, CAP_SYS_ADMIN) {
        return EPERM;
    }
    let Some(p) = super::app::path_of(task, path) else { return EFAULT };
    let priority = (flags & SWAP_FLAG_PREFER != 0).then_some((flags & SWAP_FLAG_PRIO_MASK) as i32);
    match turn_on(&files::real_path(table, &p), priority) {
        Ok(_) => 0,
        Err((e, _)) => e,
    }
}

pub fn swapoff_call(task: &Task, table: &Table, local: &Local, path: u64) -> i64 {
    if !admin::capable(local, table, CAP_SYS_ADMIN) {
        return EPERM;
    }
    let Some(p) = super::app::path_of(task, path) else { return EFAULT };
    match turn_off(&files::real_path(table, &p)) {
        Ok(_) => 0,
        Err((e, _)) => e,
    }
}
