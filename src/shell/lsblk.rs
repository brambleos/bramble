use alloc::format;
use alloc::string::String;
use core::fmt::Write as _;

use super::commands::{Ctx, Out, opts};
use crate::block;

pub fn lsblk(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("lsblk", a, "b", "") else { return 1 };
    let list = block::list();
    if list.is_empty() {
        return 0;
    }
    let width = list.iter().map(|i| i.name.len()).max().unwrap_or(0).max(4);
    let sizes: alloc::vec::Vec<String> =
        list.iter().map(|i| if o.has('b') { format!("{}", i.bytes()) } else { size(i.bytes()) }).collect();
    let size_width = sizes.iter().map(String::len).max().unwrap_or(0).max(4);
    let mut text = String::new();
    let _ = writeln!(text, "{:<width$} {:>size_width$} RO REMOVABLE MODEL", "NAME", "SIZE");
    for (i, s) in list.iter().zip(&sizes) {
        let _ = writeln!(
            text,
            "{:<width$} {s:>size_width$} {:>2} {:>9} {}",
            i.name, i.read_only as u8, i.removable as u8, i.model
        );
    }
    ctx.emit(out, text.as_bytes());
    0
}

fn size(bytes: u64) -> String {
    let mut unit = 0;
    let mut div = 1u128;
    while unit < 6 && bytes as u128 >= div * 1024 {
        unit += 1;
        div *= 1024;
    }
    let tenths = (bytes as u128 * 10 + div / 2) / div;
    let letter = b"BKMGTPE"[unit] as char;
    if unit == 0 || tenths.is_multiple_of(10) || tenths >= 1000 {
        format!("{}{letter}", (tenths + 5) / 10)
    } else {
        format!("{}.{}{letter}", tenths / 10, tenths % 10)
    }
}

#[cfg(feature = "qemu")]
pub fn blk(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    use super::commands::usage_error;
    use crate::{println, sha512, timer};

    let num = |i: usize| a.get(i).and_then(|v| v.parse::<u64>().ok());
    if a.first().is_some_and(|op| op == "queue") {
        println!("blk: SD queue depth {}", crate::sd::set_depth(num(1).map(|n| n as usize)));
        return 0;
    }
    let (Some(op), Some(name), Some(lba), Some(count)) = (a.first(), a.get(1), num(2), num(3)) else {
        usage_error("blk", "sum|time NAME LBA COUNT [PASSES] | fill NAME LBA COUNT SEED | queue [DEPTH]");
        return 1;
    };
    let Some(handle) = block::list().iter().find(|i| i.name == *name).and_then(|i| block::open(i.id)) else {
        println!("blk: {name}: no such block device");
        return 1;
    };
    let bs = handle.info.block_size as u64;
    let per = ((1 << 20) / bs).max(1);
    let mut buf = alloc::vec![0u8; (per * bs) as usize];
    let fill = op == "fill";
    let timing = op == "time";
    if !fill && !timing && op != "sum" {
        usage_error("blk", "sum|time NAME LBA COUNT [PASSES] | fill NAME LBA COUNT SEED | queue [DEPTH]");
        return 1;
    }
    let seed = if fill { num(4).unwrap_or(0) } else { 0 };
    let passes = if fill { 1 } else { num(4).unwrap_or(1) };
    for _ in 0..passes {
        let start = timer::now();
        let mut sha = sha512::Sha512::new();
        let mut done = 0;
        while done < count {
            let n = (count - done).min(per);
            let part = &mut buf[..(n * bs) as usize];
            let result = if fill {
                pattern(part, (lba + done) * bs, seed);
                handle.write(lba + done, part)
            } else {
                handle.read(lba + done, part)
            };
            if let Err(e) = result {
                println!("blk: {name}: {}", e.text());
                return 1;
            }
            if !timing {
                sha.update(part);
            }
            done += n;
            if ctx.poll() {
                return 130;
            }
        }
        if fill && let Err(e) = handle.flush() {
            println!("blk: {name}: {}", e.text());
            return 1;
        }
        let us = timer::ticks_to_us(timer::now() - start).max(1);
        let bytes = count * bs;
        let mut text = String::from(if timing { "read" } else { "sha512 " });
        if !timing {
            for b in sha.finish() {
                let _ = write!(text, "{b:02x}");
            }
        }
        let rate = bytes * 10 / us;
        let _ = writeln!(text, " {bytes} bytes in {us} us, {}.{} MB/s", rate / 10, rate % 10);
        if !ctx.emit(out, text.as_bytes()) {
            return 130;
        }
    }
    0
}

#[cfg(feature = "qemu")]
fn pattern(buf: &mut [u8], offset: u64, seed: u64) {
    for (k, word) in buf.chunks_mut(8).enumerate() {
        let i = (offset / 8 + k as u64) ^ seed;
        let x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        word.copy_from_slice(&(x ^ (x >> 29)).to_le_bytes()[..word.len()]);
    }
}
