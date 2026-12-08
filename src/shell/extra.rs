use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use core::cmp::Ordering;
use core::fmt::Write as _;

use super::commands::{here, join as join_at, locate, locate_link, may_add, may_unlink, opts, read_file, sorted_children, usage_error, Ctx, Out};
use super::more::{gather, lines};
use crate::vfs::{self, Error, Kind, Vfs};
use crate::{clock, println};

macro_rules! out {
    ($ctx:expr, $out:expr, $($arg:tt)*) => { $ctx.emit($out, format!($($arg)*).as_bytes()) };
}

pub fn cal(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("cal", a, "", "") else { return 1 };
    let (year, month) = match o.ops.as_slice() {
        [] => {
            let c = clock::civil(clock::now());
            (c.year, c.month)
        }
        [m, y] => match (m.parse::<u32>(), y.parse::<i64>()) {
            (Ok(m), Ok(y)) if (1..=12).contains(&m) => (y, m),
            _ => {
                usage_error("cal", "expected a month from 1 to 12 and a year");
                return 1;
            }
        },
        _ => {
            usage_error("cal", "expected no arguments, or a month and a year");
            return 1;
        }
    };
    let first_day = clock::days_from_civil(year, month, 1);
    let start = ((first_day + 4).rem_euclid(7)) as usize;
    let next_month = if month == 12 { clock::days_from_civil(year + 1, 1, 1) } else { clock::days_from_civil(year, month + 1, 1) };
    let days = (next_month - first_day) as usize;
    let title = format!("{} {year}", clock::MONTH_NAMES[(month - 1) as usize]);
    let pad = 20usize.saturating_sub(title.chars().count()) / 2;
    let mut text = format!("{}{title}\nSu Mo Tu We Th Fr Sa\n", " ".repeat(pad));
    let mut row = " ".repeat(3 * start);
    let mut open = true;
    for day in 1..=days {
        if !open {
            row.push(' ');
        }
        let _ = write!(row, "{day:>2}");
        open = false;
        if (start + day - 1) % 7 == 6 {
            text.push_str(row.trim_end());
            text.push('\n');
            row.clear();
            open = true;
        }
    }
    if !open {
        text.push_str(row.trim_end());
        text.push('\n');
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(0)
}

enum Val {
    Int(i64),
    Str(String),
}

enum Fail {
    Syntax,
    Zero,
}

fn truth(v: &Val) -> bool {
    match v {
        Val::Int(n) => *n != 0,
        Val::Str(s) => !s.is_empty(),
    }
}

fn text_of(v: &Val) -> String {
    match v {
        Val::Int(n) => n.to_string(),
        Val::Str(s) => s.clone(),
    }
}

fn int_of(v: &Val) -> Option<i64> {
    match v {
        Val::Int(n) => Some(*n),
        Val::Str(_) => None,
    }
}

const OPS: &[&str] = &["|", "&", "=", "!=", "<", "<=", ">", ">=", "+", "-", "*", "/", "%", "(", ")"];

struct Parser<'a> {
    toks: Vec<&'a str>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.toks.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<&'a str> {
        let t = self.toks.get(self.pos).copied();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, t: &str) -> bool {
        if self.peek() == Some(t) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn top(&mut self) -> Result<Val, Fail> {
        self.bit_or()
    }

    fn bit_or(&mut self) -> Result<Val, Fail> {
        let mut left = self.bit_and()?;
        while self.eat("|") {
            let right = self.bit_and()?;
            left = Val::Int(i64::from(truth(&left) || truth(&right)));
        }
        Ok(left)
    }

    fn bit_and(&mut self) -> Result<Val, Fail> {
        let mut left = self.compare()?;
        while self.eat("&") {
            let right = self.compare()?;
            left = Val::Int(i64::from(truth(&left) && truth(&right)));
        }
        Ok(left)
    }

    fn compare(&mut self) -> Result<Val, Fail> {
        let left = self.sum()?;
        let op = match self.peek() {
            Some("=") | Some("!=") | Some("<") | Some("<=") | Some(">") | Some(">=") => self.next(),
            _ => return Ok(left),
        };
        let Some(op) = op else { return Err(Fail::Syntax) };
        let right = self.sum()?;
        let ord = match (&left, &right) {
            (Val::Int(a), Val::Int(b)) => a.cmp(b),
            _ => text_of(&left).cmp(&text_of(&right)),
        };
        let hit = match op {
            "=" => ord == Ordering::Equal,
            "!=" => ord != Ordering::Equal,
            "<" => ord == Ordering::Less,
            "<=" => ord != Ordering::Greater,
            ">" => ord == Ordering::Greater,
            _ => ord != Ordering::Less,
        };
        Ok(Val::Int(i64::from(hit)))
    }

    fn sum(&mut self) -> Result<Val, Fail> {
        let mut left = self.product()?;
        loop {
            if self.eat("+") {
                let right = self.product()?;
                left = Val::Int(self.op("+", left, right)?);
            } else if self.eat("-") {
                let right = self.product()?;
                left = Val::Int(self.op("-", left, right)?);
            } else {
                return Ok(left);
            }
        }
    }

    fn product(&mut self) -> Result<Val, Fail> {
        let mut left = self.atom()?;
        loop {
            let op = if self.eat("*") {
                "*"
            } else if self.eat("/") {
                "/"
            } else if self.eat("%") {
                "%"
            } else {
                return Ok(left);
            };
            let right = self.atom()?;
            left = Val::Int(self.op(op, left, right)?);
        }
    }

    fn op(&self, op: &str, left: Val, right: Val) -> Result<i64, Fail> {
        let (Some(a), Some(b)) = (int_of(&left), int_of(&right)) else {
            return Err(Fail::Syntax);
        };
        match op {
            "+" => a.checked_add(b).ok_or(Fail::Syntax),
            "-" => a.checked_sub(b).ok_or(Fail::Syntax),
            "*" => a.checked_mul(b).ok_or(Fail::Syntax),
            "/" => {
                if b == 0 {
                    Err(Fail::Zero)
                } else {
                    a.checked_div(b).ok_or(Fail::Syntax)
                }
            }
            _ => {
                if b == 0 {
                    Err(Fail::Zero)
                } else {
                    a.checked_rem(b).ok_or(Fail::Syntax)
                }
            }
        }
    }

    fn atom(&mut self) -> Result<Val, Fail> {
        match self.next() {
            Some("(") => {
                let v = self.top()?;
                if self.eat(")") {
                    Ok(v)
                } else {
                    Err(Fail::Syntax)
                }
            }
            Some("length") => {
                let v = self.atom()?;
                Ok(Val::Int(text_of(&v).chars().count() as i64))
            }
            Some("substr") => {
                let s = self.atom()?;
                let p = self.atom()?;
                let n = self.atom()?;
                let (Some(pos), Some(len)) = (int_of(&p), int_of(&n)) else {
                    return Err(Fail::Syntax);
                };
                let chars: Vec<char> = text_of(&s).chars().collect();
                if pos < 1 || pos > chars.len() as i64 || len < 0 {
                    return Err(Fail::Syntax);
                }
                let start = (pos - 1) as usize;
                let end = start.saturating_add(len as usize).min(chars.len());
                Ok(Val::Str(chars[start..end].iter().collect()))
            }
            Some("index") => {
                let s = self.atom()?;
                let c = self.atom()?;
                let chars = text_of(&c);
                let mut found = 0;
                for (i, ch) in text_of(&s).chars().enumerate() {
                    if chars.contains(ch) {
                        found = i + 1;
                        break;
                    }
                }
                Ok(Val::Int(found as i64))
            }
            Some(t) => match t.parse::<i64>() {
                Ok(n) => Ok(Val::Int(n)),
                Err(_) => {
                    if OPS.contains(&t) {
                        Err(Fail::Syntax)
                    } else {
                        Ok(Val::Str(t.to_string()))
                    }
                }
            },
            None => Err(Fail::Syntax),
        }
    }
}

pub fn expr(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    if a.is_empty() {
        usage_error("expr", "missing operand");
        return 1;
    }
    let toks: Vec<&str> = a.iter().map(String::as_str).collect();
    let mut parser = Parser { toks, pos: 0 };
    match parser.top() {
        Ok(value) if parser.pos == parser.toks.len() => {
            out!(ctx, out, "{}\n", text_of(&value));
            let status = if matches!(&value, Val::Int(0)) || matches!(&value, Val::Str(s) if s.is_empty()) { 1 } else { 0 };
            ctx.end(status)
        }
        Ok(_) => {
            println!("expr: syntax error");
            ctx.end(2)
        }
        Err(Fail::Zero) => {
            println!("expr: division by zero");
            ctx.end(2)
        }
        Err(Fail::Syntax) => {
            println!("expr: syntax error");
            ctx.end(2)
        }
    }
}

pub fn shuf(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("shuf", a, "e", "ni") else { return 1 };
    let mut items: Vec<String> = Vec::new();
    let mut status = 0;
    if o.has('e') {
        items = o.ops.clone();
    } else if let Some(range) = o.get('i') {
        let parsed = range.split_once('-').and_then(|(lo, hi)| Some((lo.parse::<i64>().ok()?, hi.parse::<i64>().ok()?)));
        match parsed {
            Some((lo, hi)) if lo <= hi && hi - lo < SHUF_MAX => items = (lo..=hi).map(|n| n.to_string()).collect(),
            _ => {
                usage_error("shuf", &format!("invalid input range -- '{range}'"));
                return 1;
            }
        }
    } else {
        for (_, data) in gather(ctx, "shuf", &o.ops, input, &mut status) {
            items.extend(lines(&data).iter().map(|l| String::from_utf8_lossy(l).into_owned()));
        }
    }
    let limit = match o.get('n') {
        Some(v) => match v.parse::<usize>() {
            Ok(n) => Some(n),
            Err(_) => {
                usage_error("shuf", &format!("invalid number of lines -- '{v}'"));
                return 1;
            }
        },
        None => None,
    };
    let mut i = items.len();
    while i > 1 {
        i -= 1;
        let j = (crate::net::random() as usize) % (i + 1);
        items.swap(i, j);
    }
    let count = limit.unwrap_or(items.len());
    let mut text = String::new();
    for item in items.iter().take(count) {
        text.push_str(item);
        text.push('\n');
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

const SHUF_MAX: i64 = 1 << 20;
const TREE_DEPTH: usize = 64;

pub fn realpath(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("realpath", a, "ms", "") else { return 1 };
    if o.ops.is_empty() {
        usage_error("realpath", "missing operand");
        return 1;
    }
    let cwd = ctx.cwd.clone();
    let mut text = String::new();
    let mut status = 0;
    for op in &o.ops {
        let full = if op.starts_with('/') { op.clone() } else { join_at(&cwd, op) };
        let mut parts: Vec<&str> = Vec::new();
        for part in full.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                p => parts.push(p),
            }
        }
        let mut resolved = String::from("/");
        resolved.push_str(&parts.join("/"));
        let real = if o.has('s') { None } else { vfs::with(|fs| locate(fs, &cwd, op).ok().map(|id| fs.path(id))).flatten() };
        let missing = real.is_none() && vfs::with(|fs| locate_link(fs, &cwd, op).is_err()).unwrap_or(true);
        if (missing || (real.is_none() && !o.has('s'))) && !o.has('m') {
            println!("realpath: {op}: No such file or directory");
            status = 1;
            continue;
        }
        let _ = writeln!(text, "{}", real.unwrap_or(resolved));
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

struct Tree<'a> {
    all: bool,
    dirs_only: bool,
    max_depth: usize,
    text: &'a mut String,
    dirs: usize,
    files: usize,
    uid: u32,
    gid: u32,
}

impl Tree<'_> {
    fn walk(&mut self, fs: &Vfs, id: usize, prefix: &str, depth: usize) {
        let shown: Vec<(usize, String, bool)> = sorted_children(fs, id)
            .into_iter()
            .filter_map(|(cid, name)| fs.node(cid).map(|n| (cid, name, n.is_dir())))
            .filter(|(_, name, is_dir)| (self.all || !name.starts_with('.')) && (!self.dirs_only || *is_dir))
            .collect();
        let total = shown.len();
        for (i, (cid, name, is_dir)) in shown.iter().enumerate() {
            let last = i + 1 == total;
            let branch = if last { "└── " } else { "├── " };
            if *is_dir && !fs.node(*cid).is_some_and(|n| n.allows(self.uid, self.gid, 4)) {
                let _ = writeln!(self.text, "{prefix}{branch}{name}  [error opening dir]");
                self.dirs += 1;
                continue;
            }
            let _ = writeln!(self.text, "{prefix}{branch}{name}");
            if *is_dir {
                self.dirs += 1;
                if depth < self.max_depth.min(TREE_DEPTH) {
                    let deeper = if last { "    " } else { "│   " };
                    self.walk(fs, *cid, &format!("{prefix}{deeper}"), depth + 1);
                }
            } else {
                self.files += 1;
            }
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

pub fn tree(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("tree", a, "ad", "L") else { return 1 };
    let max_depth = match o.get('L') {
        Some(v) => match v.parse::<usize>() {
            Ok(n) => n,
            Err(_) => {
                usage_error("tree", &format!("invalid level -- '{v}'"));
                return 1;
            }
        },
        None => usize::MAX,
    };
    let start = o.ops.first().map_or(".", String::as_str);
    let mut text = String::new();
    let mut status = 0;
    let mut dirs = 0;
    let mut files = 0;
    let cwd = ctx.cwd.clone();
    let (uid, gid) = ctx.ids();
    vfs::with(|fs| {
        let Ok(id) = locate(fs, &cwd, start) else {
            let _ = writeln!(text, "{start} [error opening dir]");
            status = 1;
            return;
        };
        let Some(root) = fs.node(id).filter(|n| !n.is_dir() || n.allows(uid, gid, 4)) else {
            let _ = writeln!(text, "{start} [error opening dir]");
            status = 1;
            return;
        };
        let _ = writeln!(text, "{start}");
        if root.is_dir() {
            let mut view = Tree { all: o.has('a'), dirs_only: o.has('d'), max_depth, text: &mut text, dirs: 0, files: 0, uid, gid };
            view.walk(fs, id, "", 1);
            dirs = view.dirs;
            files = view.files;
        }
    });
    if status == 0 {
        let _ = writeln!(text);
        let _ = writeln!(text, "{}, {}", plural(dirs, "directory", "directories"), plural(files, "file", "files"));
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

fn kind_of(data: &[u8]) -> &'static str {
    if data.is_empty() {
        return "empty";
    }
    if data.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        return "PNG image data";
    }
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "JPEG image data";
    }
    if data.starts_with(b"GIF8") {
        return "GIF image data";
    }
    if data.starts_with(b"%PDF-") {
        return "PDF document";
    }
    if data.starts_with(&[0x7F, 0x45, 0x4C, 0x46]) {
        return "ELF 64-bit executable";
    }
    if data.starts_with(&[0x1F, 0x8B]) {
        return "gzip compressed data";
    }
    if data.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return "Zip archive data";
    }
    if data.iter().all(|&b| matches!(b, 0x09 | 0x0A | 0x0D | 0x20..=0x7E)) {
        return "ASCII text";
    }
    let valid = core::str::from_utf8(data).is_ok();
    let high = data.iter().any(|&b| b > 0x7F);
    let clean = data.iter().all(|&b| matches!(b, 0x09 | 0x0A | 0x0D) || b > 0x7F);
    if valid && high && clean {
        return "UTF-8 Unicode text";
    }
    "data"
}

pub fn file(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("file", a, "", "") else { return 1 };
    if o.ops.is_empty() {
        usage_error("file", "missing operand");
        return 1;
    }
    let mut text = String::new();
    let mut status = 0;
    for op in &o.ops {
        let is_dir = vfs::with(|fs| locate(fs, ctx.cwd, op).ok().and_then(|id| fs.node(id)).is_some_and(|n| n.is_dir())).unwrap_or(false);
        if is_dir {
            let _ = writeln!(text, "{op}: directory");
            continue;
        }
        match read_file(ctx, op) {
            Ok(data) => {
                let _ = writeln!(text, "{op}: {}", kind_of(&data));
            }
            Err(_) => {
                let _ = writeln!(text, "{op}: cannot open");
                status = 1;
            }
        }
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

fn split_fields(text: &str, seps: Option<&str>) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut seen = false;
    for ch in text.chars() {
        let sep = match seps {
            Some(set) => set.contains(ch),
            None => ch == ' ' || ch == '\t',
        };
        if sep {
            if seen {
                fields.push(core::mem::take(&mut field));
                seen = false;
            }
        } else {
            field.push(ch);
            seen = true;
        }
    }
    if seen {
        fields.push(field);
    }
    fields
}

pub fn column(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("column", a, "t", "s") else { return 1 };
    let mut status = 0;
    let files = gather(ctx, "column", &o.ops, input, &mut status);
    if !o.has('t') {
        let mut text = Vec::new();
        for (_, data) in &files {
            text.extend_from_slice(data);
        }
        ctx.emit(out, &text);
        return ctx.end(status);
    }
    let seps = o.get('s');
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (_, data) in &files {
        for line in lines(data) {
            rows.push(split_fields(&String::from_utf8_lossy(line), seps));
        }
    }
    let mut widths: Vec<usize> = Vec::new();
    for row in &rows {
        for (i, field) in row.iter().enumerate() {
            if i + 1 < row.len() {
                if widths.len() == i {
                    widths.push(0);
                }
                widths[i] = widths[i].max(field.chars().count());
            }
        }
    }
    let mut text = String::new();
    for row in &rows {
        for (i, field) in row.iter().enumerate() {
            text.push_str(field);
            if i + 1 < row.len() {
                for _ in 0..widths[i] + 2 - field.chars().count() {
                    text.push(' ');
                }
            }
        }
        text.push('\n');
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}

fn key_of<'a>(fields: &[&'a [u8]]) -> &'a [u8] {
    fields.first().map_or(&[], |f| f)
}

pub fn join(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("join", a, "", "t") else { return 1 };
    if o.ops.len() != 2 {
        usage_error("join", "exactly two files are needed");
        return 1;
    }
    let sep = o.get('t').map_or(' ', |s| s.chars().next().unwrap_or(' '));
    let mut status = 0;
    let files = gather(ctx, "join", &o.ops, input, &mut status);
    if files.len() != 2 {
        return ctx.end(status);
    }
    let left: Vec<Vec<&[u8]>> = lines(&files[0].1).iter().map(|l| l.split(|&b| b == sep as u8).collect()).collect();
    let right: Vec<Vec<&[u8]>> = lines(&files[1].1).iter().map(|l| l.split(|&b| b == sep as u8).collect()).collect();
    let mut text = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        let (k1, k2) = (key_of(&left[i]), key_of(&right[j]));
        match k1.cmp(k2) {
            Ordering::Equal => {
                text.extend_from_slice(k1);
                for field in left[i].iter().skip(1).chain(right[j].iter().skip(1)) {
                    text.push(sep as u8);
                    text.extend_from_slice(field);
                }
                text.push(b'\n');
                i += 1;
                j += 1;
            }
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
        }
    }
    ctx.emit(out, &text);
    ctx.end(status)
}

fn crc_update(crc: u32, byte: u8) -> u32 {
    let mut c = crc ^ ((byte as u32) << 24);
    for _ in 0..8 {
        c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
    }
    c
}

fn checksum(data: &[u8]) -> u32 {
    let mut c = data.iter().fold(0, |c, &b| crc_update(c, b));
    let mut n = data.len() as u64;
    while n > 0 {
        c = crc_update(c, (n & 0xFF) as u8);
        n >>= 8;
    }
    !c
}

pub fn cksum(ctx: &mut Ctx, a: &[String], input: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("cksum", a, "", "") else { return 1 };
    let mut status = 0;
    let files = gather(ctx, "cksum", &o.ops, input, &mut status);
    let mut text = String::new();
    for (name, data) in &files {
        let crc = checksum(data);
        if name == "-" {
            let _ = writeln!(text, "{crc} {}", data.len());
        } else {
            let _ = writeln!(text, "{crc} {} {name}", data.len());
        }
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}
fn base_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn make_link(fs: &Vfs, ctx: &Ctx, target: &str, link: &str, symbolic: bool, force: bool) -> Result<(), Error> {
    let (uid, gid) = ctx.ids();
    let cwd = here(fs, ctx.cwd);
    let (parent, name) = fs.split(cwd, link)?;
    if name.is_empty() {
        return Err(Error::NotFound);
    }
    may_add(fs, parent, uid, gid)?;
    let source = if symbolic {
        None
    } else {
        let id = locate_link(fs, ctx.cwd, target)?;
        let n = fs.node(id).ok_or(Error::NotFound)?;
        if n.is_dir() {
            return Err(Error::Permission);
        }
        if uid != 0 && n.uid != uid && !(n.allows(uid, gid, 4) && n.allows(uid, gid, 2)) {
            return Err(Error::Permission);
        }
        Some(id)
    };
    if let Ok(old) = fs.lookup(parent, name) {
        if !force {
            return Err(Error::Exists);
        }
        if Some(old) == source {
            return Ok(());
        }
        if fs.node(old).is_some_and(|n| n.is_dir()) {
            return Err(Error::IsDirectory);
        }
        may_unlink(fs, old, uid, gid)?;
        fs.remove(old, false)?;
    }
    match source {
        None => fs.symlink(parent, name, target, uid, gid).map(|_| ()),
        Some(id) => fs.link(id, parent, name).map(|_| ()),
    }
}

pub fn ln(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("ln", a, "sfnvT", "") else { return 1 };
    let symbolic = o.has('s');
    let pairs: Vec<(String, String)> = match o.ops.as_slice() {
        [] => {
            usage_error("ln", "missing file operand");
            return 1;
        }
        [target] => vec![(target.clone(), base_name(target).to_string())],
        ops => {
            let (targets, dest) = ops.split_at(ops.len() - 1);
            let dest = &dest[0];
            let into_dir = !o.has('T')
                && vfs::with(|fs| {
                    let found = if o.has('n') { locate_link(fs, ctx.cwd, dest) } else { locate(fs, ctx.cwd, dest) };
                    found.ok().and_then(|id| fs.node(id)).is_some_and(|n| n.is_dir())
                })
                .unwrap_or(false);
            if targets.len() > 1 && !into_dir {
                println!("ln: target '{dest}': Not a directory");
                return 1;
            }
            if into_dir {
                targets.iter().map(|t| (t.clone(), join_at(dest, base_name(t)))).collect()
            } else {
                vec![(targets[0].clone(), dest.clone())]
            }
        }
    };
    let mut status = 0;
    let mut text = String::new();
    for (target, link) in &pairs {
        match vfs::with(|fs| make_link(fs, ctx, target, link, symbolic, o.has('f'))).unwrap_or(Err(Error::NotFound)) {
            Ok(()) if o.has('v') => {
                let _ = writeln!(text, "'{link}' {} '{target}'", if symbolic { "->" } else { "=>" });
            }
            Ok(()) => {}
            Err(e) => {
                let what = if symbolic { "symbolic link" } else { "hard link" };
                let why = match e {
                    Error::Unsupported => "this disk cannot hold hard links",
                    Error::CrossDevice => "Invalid cross-device link",
                    Error::Permission if !symbolic => "Operation not permitted",
                    e => e.text(),
                };
                println!("ln: failed to create {what} '{link}'{}: {why}", if symbolic { String::new() } else { format!(" => '{target}'") });
                status = 1;
            }
        }
    }
    ctx.emit(out, text.as_bytes());
    status
}

pub fn readlink(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let Some(o) = opts("readlink", a, "femnqsv", "") else { return 1 };
    if o.ops.is_empty() {
        usage_error("readlink", "missing operand");
        return 1;
    }
    let canon = o.flags.iter().rev().map(|f| f.0).find(|c| "fem".contains(*c));
    let mut status = 0;
    let mut text = String::new();
    for op in &o.ops {
        let got = vfs::with(|fs| match canon {
            None => locate_link(fs, ctx.cwd, op).and_then(|id| if fs.node(id).is_some_and(|n| n.kind == Kind::Link) { fs.readlink(id) } else { Err(Error::InvalidName) }),
            Some('e') => locate(fs, ctx.cwd, op).map(|id| fs.path(id)),
            Some('f') => match locate(fs, ctx.cwd, op) {
                Ok(id) => Ok(fs.path(id)),
                Err(Error::NotFound) => {
                    let (parent, name) = fs.split(here(fs, ctx.cwd), op)?;
                    Ok(join_at(&fs.path(parent), name))
                }
                Err(e) => Err(e),
            },
            _ => Ok(match locate(fs, ctx.cwd, op) {
                Ok(id) => fs.path(id),
                Err(_) => {
                    let full = if op.starts_with('/') { op.clone() } else { join_at(ctx.cwd, op) };
                    let mut parts: Vec<&str> = Vec::new();
                    for p in full.split('/') {
                        match p {
                            "" | "." => {}
                            ".." => {
                                parts.pop();
                            }
                            p => parts.push(p),
                        }
                    }
                    format!("/{}", parts.join("/"))
                }
            }),
        })
        .unwrap_or(Err(Error::NotFound));
        match got {
            Ok(p) => {
                text.push_str(&p);
                if !o.has('n') || o.ops.len() > 1 {
                    text.push('\n');
                }
            }
            Err(e) => {
                if o.has('v') {
                    println!("readlink: {op}: {}", e.text());
                }
                status = 1;
            }
        }
    }
    ctx.emit(out, text.as_bytes());
    status
}
