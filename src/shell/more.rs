use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use core::cmp::Ordering;
use core::fmt::Write as _;

use super::commands::{read_file, usage_error, opts, Ctx, Out};
use crate::println;

macro_rules! out {
    ($ctx:expr, $out:expr, $($arg:tt)*) => { $ctx.emit($out, format!($($arg)*).as_bytes()) };
}

struct Bytes<'a>(&'a mut Vec<u8>);

impl core::fmt::Write for Bytes<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

pub(super) fn gather(ctx: &mut Ctx, cmd: &str, ops: &[String], input: Option<&[u8]>, status: &mut i32) -> Vec<(String, Vec<u8>)> {
    let dash = [String::from("-")];
    let ops = if ops.is_empty() { &dash[..] } else { ops };
    let mut input = input;
    let mut all = Vec::new();
    for op in ops {
        if ctx.interrupted {
            break;
        }
        if op == "-" {
            if let Some(data) = input.take() {
                all.push((op.clone(), data.to_vec()));
            }
            continue;
        }
        match read_file(ctx, op) {
            Ok(data) => all.push((op.clone(), data)),
            Err(e) => {
                println!("{cmd}: {op}: {}", e.text());
                *status = 1;
            }
        }
    }
    all
}

pub(super) fn lines(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }
    data.strip_suffix(b"\n").unwrap_or(data).split(|&b| b == b'\n').collect()
}

fn width_of(cmd: &str, value: Option<&str>, fallback: usize) -> Option<usize> {
    match value {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => Some(n),
            _ => {
                println!("{cmd}: invalid number -- '{v}'");
                None
            }
        },
        None => Some(fallback),
    }
}

pub fn arch(ctx: &mut Ctx, _a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    out!(ctx, out, "aarch64\n");
    ctx.end(0)
}

pub fn nproc(ctx: &mut Ctx, _a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    out!(ctx, out, "{}\n", crate::smp::online());
    ctx.end(0)
}

pub fn nl(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("nl", a, "", "b") else { return 1 };
    let every = o.get('b') == Some("a");
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "nl", &o.ops, input, &mut status) {
        let mut n = 0;
        for line in lines(&data) {
            if line.is_empty() && !every {
                text.extend_from_slice(b"       \n");
                continue;
            }
            n += 1;
            let _ = write!(Bytes(&mut text), "{n:>6}\t");
            text.extend_from_slice(line);
            text.push(b'\n');
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn fold(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("fold", a, "s", "w") else { return 1 };
    let Some(width) = width_of("fold", o.get('w'), 80) else { return 1 };
    let space = o.has('s');
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "fold", &o.ops, input, &mut status) {
        for line in lines(&data) {
            let mut rest = line;
            while !rest.is_empty() {
                if rest.len() <= width {
                    text.extend_from_slice(rest);
                    text.push(b'\n');
                    break;
                }
                let head = &rest[..width];
                let cut = if space { head.iter().rposition(|&b| b == b' ').map_or(width, |i| i + 1) } else { width };
                text.extend_from_slice(&rest[..cut]);
                text.push(b'\n');
                rest = &rest[cut..];
            }
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn paste(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("paste", a, "s", "d") else { return 1 };
    let serial = o.has('s');
    let delims: Vec<u8> = match o.get('d') {
        Some(d) if !d.is_empty() => d.bytes().collect(),
        _ => vec![b'\t'],
    };
    let mut status = 0;
    let files = gather(ctx, "paste", &o.ops, input, &mut status);
    let mut text = Vec::new();
    if serial {
        for (_, data) in &files {
            let ls = lines(data);
            for (i, line) in ls.iter().enumerate() {
                if i > 0 {
                    text.push(delims[(i - 1) % delims.len()]);
                }
                text.extend_from_slice(line);
            }
            text.push(b'\n');
        }
    } else {
        let parsed: Vec<Vec<&[u8]>> = files.iter().map(|(_, d)| lines(d)).collect();
        let count = parsed.iter().map(Vec::len).max().unwrap_or(0);
        for i in 0..count {
            for (j, ls) in parsed.iter().enumerate() {
                if j > 0 {
                    text.push(delims[(j - 1) % delims.len()]);
                }
                if let Some(line) = ls.get(i) {
                    text.extend_from_slice(line);
                }
            }
            text.push(b'\n');
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn expand(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("expand", a, "", "t") else { return 1 };
    let Some(step) = width_of("expand", o.get('t'), 8) else { return 1 };
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "expand", &o.ops, input, &mut status) {
        let mut col = 0;
        for b in data {
            match b {
                b'\t' => {
                    let n = step - col % step;
                    text.extend(core::iter::repeat_n(b' ', n));
                    col += n;
                }
                b'\n' | b'\r' => {
                    col = 0;
                    text.push(b);
                }
                _ => {
                    text.push(b);
                    col += 1;
                }
            }
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn unexpand(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("unexpand", a, "a", "t") else { return 1 };
    let all = o.has('a');
    let Some(step) = width_of("unexpand", o.get('t'), 8) else { return 1 };
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "unexpand", &o.ops, input, &mut status) {
        let (mut col, mut leading, mut spaces) = (0usize, true, 0usize);
        for &b in &data {
            if b == b' ' && (leading || all) {
                spaces += 1;
                col += 1;
                if col % step == 0 {
                    text.push(if spaces > 1 { b'\t' } else { b' ' });
                    spaces = 0;
                }
                continue;
            }
            text.extend(core::iter::repeat_n(b' ', spaces));
            spaces = 0;
            match b {
                b'\n' => {
                    col = 0;
                    leading = true;
                }
                b'\t' => col += step - col % step,
                _ => {
                    col += 1;
                    leading = false;
                }
            }
            text.push(b);
        }
        text.extend(core::iter::repeat_n(b' ', spaces));
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn cmp(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    let files = gather(ctx, "cmp", a, input, &mut status);
    if files.len() != 2 {
        return ctx.end(1);
    }
    let (na, da) = &files[0];
    let (nb, db) = &files[1];
    let n = da.len().min(db.len());
    for i in 0..n {
        if da[i] != db[i] {
            let line = 1 + da[..i].iter().filter(|&&b| b == b'\n').count();
            out!(ctx, out, "{na} {nb} differ: byte {}, line {line}\n", i + 1);
            return ctx.end(1);
        }
    }
    if da.len() != db.len() {
        let (short, len) = if da.len() < db.len() { (na, da.len()) } else { (nb, db.len()) };
        out!(ctx, out, "cmp: EOF on {short} after byte {len}\n");
        return ctx.end(1);
    }
    ctx.end(status)
}

pub fn comm(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("comm", a, "123", "") else { return 1 };
    let mut status = 0;
    let files = gather(ctx, "comm", &o.ops, input, &mut status);
    if files.len() != 2 {
        return ctx.end(1);
    }
    let la = lines(&files[0].1);
    let lb = lines(&files[1].1);
    let only1 = !o.has('1');
    let only2 = !o.has('2');
    let only3 = !o.has('3');
    let tab2 = if only1 { 1 } else { 0 };
    let tab3 = only1 as usize + only2 as usize;
    let mut text = Vec::new();
    let mut i = 0;
    let mut j = 0;
    while i < la.len() && j < lb.len() {
        match la[i].cmp(lb[j]) {
            Ordering::Less => {
                if only1 {
                    text.extend_from_slice(la[i]);
                    text.push(b'\n');
                }
                i += 1;
            }
            Ordering::Greater => {
                if only2 {
                    text.extend(core::iter::repeat_n(b'\t', tab2));
                    text.extend_from_slice(lb[j]);
                    text.push(b'\n');
                }
                j += 1;
            }
            Ordering::Equal => {
                if only3 {
                    text.extend(core::iter::repeat_n(b'\t', tab3));
                    text.extend_from_slice(la[i]);
                    text.push(b'\n');
                }
                i += 1;
                j += 1;
            }
        }
    }
    while i < la.len() {
        if only1 {
            text.extend_from_slice(la[i]);
            text.push(b'\n');
        }
        i += 1;
    }
    while j < lb.len() {
        if only2 {
            text.extend(core::iter::repeat_n(b'\t', tab2));
            text.extend_from_slice(lb[j]);
            text.push(b'\n');
        }
        j += 1;
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn xxd(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("xxd", a, "", "ls") else { return 1 };
    let start = match o.get('s') {
        Some(v) => match v.parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                println!("xxd: invalid offset -- '{v}'");
                return 1;
            }
        },
        None => 0,
    };
    let limit = match o.get('l') {
        Some(v) => match v.parse::<usize>() {
            Ok(n) => Some(n),
            Err(_) => {
                println!("xxd: invalid length -- '{v}'");
                return 1;
            }
        },
        None => None,
    };
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "xxd", &o.ops, input, &mut status) {
        let end = limit.map_or(data.len(), |l| start.saturating_add(l).min(data.len()));
        let mut off = start;
        let mut i = start;
        while i < end {
            let chunk = &data[i..end.min(i + 16)];
            let _ = write!(Bytes(&mut text), "{off:08x}: ");
            let mut padded = [0u8; 16];
            padded[..chunk.len()].copy_from_slice(chunk);
            for (g, pair) in padded.chunks(2).enumerate() {
                if g > 0 {
                    text.push(b' ');
                }
                if g * 2 < chunk.len() {
                    let _ = write!(Bytes(&mut text), "{:02x}{:02x}", pair[0], pair[1]);
                } else {
                    text.extend_from_slice(b"    ");
                }
            }
            text.extend_from_slice(b"  ");
            for &b in chunk {
                text.push(if (0x20..=0x7e).contains(&b) { b } else { b'.' });
            }
            text.push(b'\n');
            off += chunk.len();
            i += chunk.len();
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn hexdump(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("hexdump", a, "C", "") else { return 1 };
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "hexdump", &o.ops, input, &mut status) {
        let mut off = 0usize;
        let mut i = 0usize;
        while i < data.len() {
            let chunk = &data[i..(i + 16).min(data.len())];
            let _ = write!(Bytes(&mut text), "{off:08x}  ");
            for (k, &b) in chunk.iter().enumerate() {
                let _ = write!(Bytes(&mut text), "{b:02x}");
                if k < 15 {
                    text.push(b' ');
                    if k == 7 {
                        text.push(b' ');
                    }
                }
            }
            for _ in chunk.len()..16 {
                text.extend_from_slice(b"   ");
            }
            text.extend_from_slice(b"  |");
            for &b in chunk {
                text.push(if (0x20..=0x7e).contains(&b) { b } else { b'.' });
            }
            text.extend_from_slice(b"|\n");
            off += chunk.len();
            i += chunk.len();
        }
        let _ = writeln!(Bytes(&mut text), "{:08x}", data.len());
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn od(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("od", a, "c", "") else { return 1 };
    let chars = o.has('c');
    let mut status = 0;
    let mut text = Vec::new();
    for (_, data) in gather(ctx, "od", &o.ops, input, &mut status) {
        let mut off = 0usize;
        let mut i = 0usize;
        while i < data.len() {
            let end = (i + 16).min(data.len());
            let _ = write!(Bytes(&mut text), "{off:07o}");
            if chars {
                for &b in &data[i..end] {
                    match b {
                        b'\n' => text.extend_from_slice(b"  \\n"),
                        b'\t' => text.extend_from_slice(b"  \\t"),
                        b'\r' => text.extend_from_slice(b"  \\r"),
                        0 => text.extend_from_slice(b"  \\0"),
                        c if (0x20..=0x7e).contains(&c) => {
                            text.extend_from_slice(b"   ");
                            text.push(c);
                        }
                        c => {
                            let _ = write!(Bytes(&mut text), " {c:03o}");
                        }
                    }
                }
            } else {
                text.push(b' ');
                let mut first = true;
                let mut k = i;
                while k < end {
                    let lo = data[k] as u32;
                    let hi = data.get(k + 1).copied().unwrap_or(0) as u32;
                    if !first {
                        text.push(b' ');
                    }
                    first = false;
                    let _ = write!(Bytes(&mut text), "{:06o}", lo | (hi << 8));
                    k += 2;
                }
            }
            text.push(b'\n');
            off += end - i;
            i = end;
        }
        let _ = writeln!(Bytes(&mut text), "{:07o}", data.len());
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

pub fn factor(ctx: &mut Ctx, a: &[String], _input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut text = Vec::new();
    let mut bad = false;
    for arg in a {
        let Ok(value) = arg.parse::<u64>() else {
            println!("factor: '{arg}': invalid argument");
            bad = true;
            continue;
        };
        if value < 1 {
            println!("factor: '{arg}': invalid argument");
            bad = true;
            continue;
        }
        let mut parts: Vec<u64> = Vec::new();
        factorize(value, &mut parts);
        parts.sort_unstable();
        text.extend_from_slice(arg.as_bytes());
        text.push(b':');
        for p in &parts {
            let _ = write!(Bytes(&mut text), " {p}");
        }
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    if bad { 1 } else { ctx.end(0) }
}

fn iec(n: u64) -> String {
    if n < 1024 {
        return n.to_string();
    }
    let n = n as u128;
    let mut unit: u128 = 1024;
    let mut k = 0;
    loop {
        let tenths = (n * 10).div_ceil(unit);
        if tenths < 100 {
            return format!("{}.{}{}", tenths / 10, tenths % 10, b"KMGTPE"[k] as char);
        }
        let whole = n.div_ceil(unit);
        if whole < 1024 || k == 5 {
            return format!("{whole}{}", b"KMGTPE"[k] as char);
        }
        unit *= 1024;
        k += 1;
    }
}

pub fn numfmt(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut to = false;
    let mut nums: Vec<String> = Vec::new();
    for arg in a {
        if arg == "--to=iec" {
            to = true;
        } else if arg.starts_with('-') {
            usage_error("numfmt", &format!("unrecognized option '{arg}'"));
            return 1;
        } else {
            nums.push(arg.clone());
        }
    }
    if !to {
        usage_error("numfmt", "missing option '--to=iec'");
        return 1;
    }
    if nums.is_empty() {
        let Some(data) = input else {
            usage_error("numfmt", "missing operand");
            return 1;
        };
        for line in data.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            match core::str::from_utf8(line) {
                Ok(s) => nums.push(s.to_string()),
                Err(_) => {
                    println!("numfmt: invalid number");
                    return 1;
                }
            }
        }
    }
    let mut text = Vec::new();
    for arg in &nums {
        let Ok(n) = arg.parse::<u64>() else {
            println!("numfmt: invalid number: '{arg}'");
            return 1;
        };
        text.extend_from_slice(iec(n).as_bytes());
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    ctx.end(0)
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8], hash: &mut [u8; 32]) {
    let mut h = [0x6a09e667u32, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let bits = (data.len() as u64) * 8;
    let mut block = |chunk: &[u8; 64]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = ((chunk[i * 4] as u32) << 24) | ((chunk[i * 4 + 1] as u32) << 16) | ((chunk[i * 4 + 2] as u32) << 8) | chunk[i * 4 + 3] as u32;
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) = (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    };
    let (blocks, rest) = data.as_chunks::<64>();
    for some in blocks.chunks(1024) {
        some.iter().for_each(&mut block);
        crate::fiber::share();
    }
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    tail[n - 8..n].copy_from_slice(&bits.to_be_bytes());
    tail[..n].as_chunks::<64>().0.iter().for_each(&mut block);
    for i in 0..8 {
        hash[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
}

pub fn sha256sum(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    let files = gather(ctx, "sha256sum", a, input, &mut status);
    let mut text = Vec::new();
    for (name, data) in &files {
        let mut hash = [0u8; 32];
        sha256(data, &mut hash);
        for b in hash {
            let _ = write!(Bytes(&mut text), "{b:02x}");
        }
        text.extend_from_slice(b"  ");
        text.extend_from_slice(name.as_bytes());
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

fn md5(data: &[u8], hash: &mut [u8; 16]) {
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let bits = (data.len() as u64) * 8;
    let mut block = |chunk: &[u8; 64]| {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = (chunk[i * 4] as u32) | ((chunk[i * 4 + 1] as u32) << 8) | ((chunk[i * 4 + 2] as u32) << 16) | ((chunk[i * 4 + 3] as u32) << 24);
        }
        let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            let tmp = d;
            d = c;
            c = b;
            b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
    };
    let (blocks, rest) = data.as_chunks::<64>();
    for some in blocks.chunks(1024) {
        some.iter().for_each(&mut block);
        crate::fiber::share();
    }
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let n = if rest.len() < 56 { 64 } else { 128 };
    tail[n - 8..n].copy_from_slice(&bits.to_le_bytes());
    tail[..n].as_chunks::<64>().0.iter().for_each(&mut block);
    for i in 0..16 {
        hash[i] = (h[i / 4] >> (8 * (i % 4))) as u8;
    }
}

pub fn md5sum(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let mut status = 0;
    let files = gather(ctx, "md5sum", a, input, &mut status);
    let mut text = Vec::new();
    for (name, data) in &files {
        let mut hash = [0u8; 16];
        md5(data, &mut hash);
        for b in hash {
            let _ = write!(Bytes(&mut text), "{b:02x}");
        }
        text.extend_from_slice(b"  ");
        text.extend_from_slice(name.as_bytes());
        text.push(b'\n');
    }
    ctx.emit(out, &text);
    ctx.end(status)
}
fn mul_mod(a: u64, b: u64, m: u64) -> u64 {
    ((a as u128 * b as u128) % m as u128) as u64
}

fn pow_mod(mut b: u64, mut e: u64, m: u64) -> u64 {
    let mut r = 1 % m;
    b %= m;
    while e > 0 {
        if e & 1 == 1 {
            r = mul_mod(r, b, m);
        }
        b = mul_mod(b, b, m);
        e >>= 1;
    }
    r
}

fn is_prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for p in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if n.is_multiple_of(p) {
            return n == p;
        }
    }
    let (mut d, mut s) = (n - 1, 0);
    while d.is_multiple_of(2) {
        d /= 2;
        s += 1;
    }
    'next: for a in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let mut x = pow_mod(a, d, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        for _ in 1..s {
            x = mul_mod(x, x, n);
            if x == n - 1 {
                continue 'next;
            }
        }
        return false;
    }
    true
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn rho(n: u64) -> u64 {
    if n.is_multiple_of(2) {
        return 2;
    }
    let mut c = 1u64;
    loop {
        let f = |x: u64| (mul_mod(x, x, n) + c) % n;
        let (mut x, mut y, mut d) = (2u64, 2u64, 1u64);
        while d == 1 {
            x = f(x);
            y = f(f(y));
            d = gcd(x.abs_diff(y), n);
        }
        if d != n {
            return d;
        }
        c += 1;
    }
}

fn factorize(n: u64, out: &mut Vec<u64>) {
    if n == 1 {
        return;
    }
    let mut n = n;
    for p in [2u64, 3, 5, 7, 11, 13] {
        while n.is_multiple_of(p) {
            out.push(p);
            n /= p;
        }
    }
    if n == 1 {
        return;
    }
    if is_prime(n) {
        out.push(n);
        return;
    }
    let d = rho(n);
    factorize(d, out);
    factorize(n / d, out);
}
