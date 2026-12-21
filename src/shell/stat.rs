// stat: what the file system knows of a file.
//
// `stat FILE` prints the block it always printed here. The forms of the Mac's stat
// (-f FORMAT, -l, -r, -s, -x, with -F, -L, -n, -q, -t) and those of Linux's
// (-c FORMAT, --format, --printf) stand beside it, because scripts from both worlds
// ask for single fields and compare the answer letter by letter.
//
// Times are whole seconds here, and a file's birth is not kept: where the Mac has it,
// the time of its last change of content stands in.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

use super::commands::{Ctx, Out, group_name, locate, locate_link, mode_letters, plain_stat, strftime, usage_error, user_name};
use super::procps::{Word, Words};
use crate::vfs::{self, Attrs, Error, Kind};
use crate::{println, tz};

/// One file, under the name it was asked for.
struct File {
    name: String,
    ino: u64,
    a: Attrs,
    target: String,
    mount: String,
}

impl File {
    /// `mount`: the folder of its volume is wanted too.
    fn find(ctx: &Ctx, op: &str, follow: bool, mount: bool) -> Result<Self, Error> {
        crate::netfs::patient(|| {
            vfs::with(|fs| {
                let id = if follow { locate(fs, ctx.cwd, op).or_else(|_| locate_link(fs, ctx.cwd, op)) } else { locate_link(fs, ctx.cwd, op) }?;
                let a = fs.attrs(id).ok_or(Error::NotFound)?;
                let target = if a.kind == Kind::Link { fs.readlink(id)? } else { String::new() };
                let volume = fs.volume_of(id).filter(|_| mount);
                let mount = volume.and_then(|v| fs.volumes().into_iter().find(|x| fs.volume_of(x.id) == Some(v))).map_or_else(|| "/".to_string(), |x| x.path);
                Ok(Self { name: op.to_string(), ino: vfs::inode(id) as u64, a, target, mount })
            })
            .unwrap_or(Err(Error::Busy))
        })
    }

    fn mode(&self) -> u32 {
        let kind = match self.a.kind {
            Kind::Dir => 0o040000,
            Kind::Link => 0o120000,
            Kind::Null => 0o020000,
            Kind::File => 0o100000,
            Kind::Fifo => 0o010000,
            Kind::Socket => 0o140000,
        };
        kind | self.a.mode as u32
    }

    /// The device a special file stands for; /dev/null is the one the file system holds.
    fn device(&self) -> (u64, u64) {
        if self.a.kind == Kind::Null { (1, 3) } else { (0, 0) }
    }

    fn mark(&self) -> &'static str {
        match self.a.kind {
            Kind::Dir => "/",
            Kind::Link => "@",
            Kind::Fifo => "|",
            Kind::Socket => "=",
            Kind::File if self.a.mode & 0o111 != 0 => "*",
            _ => "",
        }
    }

    fn blocks(&self) -> u64 {
        self.a.size.div_ceil(512)
    }

    fn letters(&self) -> String {
        mode_letters(self.a.kind, self.a.mode)
    }
}

/// `%[flags][width][.precision]` and what stands behind.
#[derive(Default, Clone, Copy)]
struct Spec {
    alt: bool,
    plus: bool,
    minus: bool,
    zero: bool,
    blank: bool,
    width: usize,
    precision: Option<usize>,
}

impl Spec {
    /// Reads the flags and the numbers; `s` starts behind the percent sign.
    fn read(s: &str) -> (Self, &str) {
        let mut spec = Self::default();
        let mut rest = s;
        loop {
            match rest.as_bytes().first() {
                Some(b'#') => spec.alt = true,
                Some(b'+') => spec.plus = true,
                Some(b'-') => spec.minus = true,
                Some(b'0') => spec.zero = true,
                Some(b' ') => spec.blank = true,
                _ => break,
            }
            rest = &rest[1..];
        }
        (spec.width, rest) = number(rest);
        if let Some(r) = rest.strip_prefix('.') {
            let (p, r) = number(r);
            (spec.precision, rest) = (Some(p), r);
        }
        (spec, rest)
    }

    fn text(&self, out: &mut String, s: &str) {
        let cut: String = s.chars().take(self.precision.unwrap_or(usize::MAX)).collect();
        self.pad(out, "", &cut, false);
    }

    fn number(&self, out: &mut String, sign: &str, digits: &str) {
        let digits = match self.precision {
            Some(p) if digits.len() < p => format!("{digits:0>p$}"),
            _ => digits.to_string(),
        };
        self.pad(out, sign, &digits, self.zero && self.precision.is_none());
    }

    fn pad(&self, out: &mut String, front: &str, body: &str, zeros: bool) {
        let gap = self.width.saturating_sub(front.chars().count() + body.chars().count());
        match (self.minus, zeros) {
            (true, _) => {
                let _ = write!(out, "{front}{body}{:gap$}", "");
            }
            (_, true) => {
                let _ = write!(out, "{front}{:0>gap$}{body}", "");
            }
            _ => {
                let _ = write!(out, "{:gap$}{front}{body}", "");
            }
        }
    }
}

/// A decimal number, at most 4095, and what stands behind it.
fn number(s: &str) -> (usize, &str) {
    let end = s.bytes().position(|b| !b.is_ascii_digit()).unwrap_or(s.len());
    let n = s[..end].bytes().fold(0, |n: usize, b| (n * 10 + (b - b'0') as usize).min(4095));
    (n, &s[end..])
}

/// One field of the Mac's: a number, words, or both.
struct Field {
    number: Option<u64>,
    words: Option<String>,
    /// The way it is written when the format does not say: `D`, `O`, `U` or `S`.
    usual: char,
    time: bool,
}

impl Field {
    fn plain(n: u64) -> Option<Self> {
        Some(Self { number: Some(n), words: None, usual: 'U', time: false })
    }

    fn both(n: u64, words: String, usual: char) -> Option<Self> {
        Some(Self { number: Some(n), words: Some(words), usual, time: false })
    }

    fn words(w: &str) -> Option<Self> {
        Some(Self { number: None, words: Some(w.to_string()), usual: 'S', time: false })
    }

    /// The field `letter` of `f`, or the part of it `part` (H, M, L) names. `None`: there is none.
    fn of(f: &File, letter: char, part: Option<char>, spoken: bool, times: &str) -> Option<Self> {
        let (mode, dev) = (f.mode(), f.device());
        let time = |t: u64| Some(Self { number: Some(t), words: Some(strftime(times, t)), usual: 'D', time: true });
        match (letter, part) {
            // The one device number there is, as stat(2) gives it: major 0, minor 1.
            ('d', None | Some('L')) => Self::both(1, "root".to_string(), 'U'),
            ('d', Some('H')) => Self::both(0, "root".to_string(), 'U'),
            ('r', None) => Self::both(dev.0 << 8 | dev.1, if dev.0 == 1 { "null" } else { "???" }.to_string(), 'U'),
            ('r', Some('H')) => Self::both(dev.0, if dev.0 == 1 { "null" } else { "???" }.to_string(), 'U'),
            ('r', Some('L')) => Self::both(dev.1, if dev.0 == 1 { "null" } else { "???" }.to_string(), 'U'),
            ('i', None) => Self::plain(f.ino),
            ('p', None) => Self::both(mode as u64, f.letters(), 'O'),
            ('p', Some('H')) => Self::both((mode >> 12) as u64, f.letters().get(1..4)?.to_string(), 'O'),
            ('p', Some('M')) => Self::both((mode >> 9 & 7) as u64, f.letters().get(4..7)?.to_string(), 'O'),
            ('p', Some('L')) => Self::both((mode & 0o777) as u64, f.letters().get(7..10)?.to_string(), 'O'),
            ('l', None) => Self::plain(f.a.nlink as u64),
            ('u', None) => Self::both(f.a.uid as u64, user_name(f.a.uid), 'U'),
            ('g', None) => Self::both(f.a.gid as u64, group_name(f.a.gid), 'U'),
            ('a', None) => time(f.a.atime),
            ('m' | 'B', None) => time(f.a.mtime),
            ('c', None) => time(f.a.ctime),
            ('z', None) => Self::plain(f.a.size),
            ('b', None) => Self::plain(f.blocks()),
            ('k', None) => Self::plain(4096),
            ('v', None) => Self::plain(0),
            ('f', None) => Self::both(0, "-".to_string(), 'U'),
            ('N', None) => Self::words(&f.name),
            ('T', None | Some('L')) => Self::words(f.mark()),
            ('T', Some('H')) => Self::words(match f.a.kind {
                Kind::Dir => "Directory",
                Kind::Link => "Symbolic Link",
                Kind::Null => "Character Device",
                Kind::File => "Regular File",
                Kind::Fifo => "Fifo File",
                Kind::Socket => "Socket",
            }),
            ('Y', None) if f.a.kind != Kind::Link => Self::words(""),
            ('Y', None) => Self::words(&format!("{}{}", if spoken { " -> " } else { "" }, f.target)),
            ('Z', _) if spoken => None,
            ('Z', None | Some('H' | 'L')) if f.a.kind == Kind::Null => Self::words(&format!("{},{}", dev.0, dev.1)),
            ('Z', None) => Self::plain(f.a.size),
            _ => None,
        }
    }
}

/// Writes `f` in the Mac's `format`. The error is the part of the format that means nothing.
fn mac(out: &mut String, f: &File, format: &str, times: &str, nth: usize) -> Result<(), String> {
    let mut rest = format;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let here = &rest[at..];
        let single = match here.as_bytes().get(1) {
            Some(b'%') => Some("%".to_string()),
            Some(b'n') => Some("\n".to_string()),
            Some(b't') => Some("\t".to_string()),
            Some(b'@') => Some(nth.to_string()),
            _ => None,
        };
        if let Some(s) = single {
            out.push_str(&s);
            rest = &here[2..];
            continue;
        }
        let (spec, mut s) = Spec::read(&here[1..]);
        let mut take = |set: &str| {
            let c = s.chars().next().filter(|c| set.contains(*c))?;
            s = &s[1..];
            Some(c)
        };
        let way = take("DOUXFS");
        let part = take("HML");
        let letter = s.chars().next();
        let end = here.len() - s.len() + letter.map_or(0, char::len_utf8);
        let bad = || here[..end].to_string();
        let field = letter.and_then(|l| Field::of(f, l, part, way == Some('S'), times)).ok_or_else(bad)?;
        match (way.unwrap_or(field.usual), field.number, &field.words) {
            ('S', _, Some(w)) => spec.text(out, w),
            ('F', Some(n), _) if field.time => {
                let digits = spec.precision.unwrap_or(9);
                let text = if digits == 0 { n.to_string() } else { format!("{n}.{:0<digits$}", "") };
                Spec { precision: None, ..spec }.number(out, "", &text);
            }
            ('D', Some(n), _) => spec.number(out, if spec.plus { "+" } else if spec.blank { " " } else { "" }, &n.to_string()),
            ('U', Some(n), _) => spec.number(out, "", &n.to_string()),
            ('O', Some(n), _) => spec.number(out, if spec.alt && n != 0 { "0" } else { "" }, &format!("{n:o}")),
            ('X', Some(n), _) => spec.number(out, if spec.alt && n != 0 { "0x" } else { "" }, &format!("{n:x}")),
            _ => return Err(bad()),
        }
        rest = &here[end..];
    }
    out.push_str(rest);
    Ok(())
}

/// One field of Linux's: whether it is a number, and its text.
fn linux_field(f: &File, letter: char) -> (bool, String) {
    let words = |t: u64| format!("{}.000000000 {}", strftime("%Y-%m-%d %H:%M:%S", t), tz::numeric(tz::offset(t)));
    let dev = f.device();
    match letter {
        'a' => (true, format!("{:o}", f.a.mode)),
        'A' => (false, f.letters()),
        'b' => (true, f.blocks().to_string()),
        'B' => (true, "512".to_string()),
        'd' => (true, "1".to_string()),
        'D' => (true, "1".to_string()),
        'f' => (true, format!("{:x}", f.mode())),
        'F' => (
            false,
            match f.a.kind {
                Kind::Dir => "directory",
                Kind::Link => "symbolic link",
                Kind::Null => "character special file",
                Kind::File if f.a.size == 0 => "regular empty file",
                Kind::File => "regular file",
                Kind::Fifo => "fifo",
                Kind::Socket => "socket",
            }
            .to_string(),
        ),
        'g' => (true, f.a.gid.to_string()),
        'G' => (false, group_name(f.a.gid)),
        'h' => (true, f.a.nlink.to_string()),
        'i' => (true, f.ino.to_string()),
        'm' => (false, f.mount.clone()),
        'n' => (false, f.name.clone()),
        'N' if f.a.kind == Kind::Link => (false, format!("'{}' -> '{}'", f.name, f.target)),
        'N' => (false, format!("'{}'", f.name)),
        'o' => (true, "4096".to_string()),
        's' => (true, f.a.size.to_string()),
        't' => (true, format!("{:x}", dev.0)),
        'T' => (true, format!("{:x}", dev.1)),
        'u' => (true, f.a.uid.to_string()),
        'U' => (false, user_name(f.a.uid)),
        'w' => (false, "-".to_string()),
        'W' => (true, "0".to_string()),
        'x' => (false, words(f.a.atime)),
        'X' => (true, f.a.atime.to_string()),
        'y' => (false, words(f.a.mtime)),
        'Y' => (true, f.a.mtime.to_string()),
        'z' => (false, words(f.a.ctime)),
        'Z' => (true, f.a.ctime.to_string()),
        _ => (false, "?".to_string()),
    }
}

/// Writes `f` in Linux's `format`; with `escapes` (--printf) `\n` and its like are read too.
fn linux(out: &mut String, f: &File, format: &str, escapes: bool) {
    let mut rest = format;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        match c {
            '%' if after.starts_with('%') => {
                out.push('%');
                rest = &after[1..];
            }
            '%' => {
                let (spec, s) = Spec::read(after);
                let Some(letter) = s.chars().next() else {
                    out.push('%');
                    rest = after;
                    continue;
                };
                let (number, text) = linux_field(f, letter);
                let front = match letter {
                    'a' if spec.alt => "0",
                    'f' | 'D' | 't' | 'T' if spec.alt => "0x",
                    _ => "",
                };
                if number { spec.number(out, front, &text) } else { spec.text(out, &text) }
                rest = &s[letter.len_utf8()..];
            }
            '\\' if escapes => {
                let e = after.chars().next();
                rest = &after[e.map_or(0, char::len_utf8)..];
                match e {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('a') => out.push('\x07'),
                    Some('b') => out.push('\x08'),
                    Some('e') => out.push('\x1b'),
                    Some('0'..='7') => {
                        let digits = after.bytes().take(3).take_while(|b| (b'0'..=b'7').contains(b)).count();
                        out.push((u32::from_str_radix(&after[..digits], 8).unwrap_or(0) as u8) as char);
                        rest = &after[digits..];
                    }
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            }
            c => {
                out.push(c);
                rest = after;
            }
        }
    }
}

const SHORT: &str = "%d %i %Sp %l %Su %Sg %r %z \"%Sa\" \"%Sm\" \"%Sc\" \"%SB\" %k %b %#Xf %N";
const RAW: &str = "%d %i %#p %l %u %g %r %z %a %m %c %B %k %b %f %N";
const LIST: &str = "%Sp %l %Su %Sg %Z %Sm %N%SY";
const LIST_MARKED: &str = "%Sp %l %Su %Sg %Z %Sm %N%T%SY";
const SHELL: &str = "st_dev=%d st_ino=%i st_mode=%#p st_nlink=%l st_uid=%u st_gid=%g st_rdev=%r st_size=%z st_atime=%a st_mtime=%m st_ctime=%c st_birthtime=%B st_blksize=%k st_blocks=%b st_flags=%f";
const BLOCK: &str = "  File: \"%N\"\n  Size: %-11z  FileType: %HT\n  Mode: (%Mp%03OLp/%.10Sp)         Uid: (%5u/%8Su)  Gid: (%5g/%8Sg)\nDevice: %Hd,%Ld   Inode: %i    Links: %l\nAccess: %Sa\nModify: %Sm\nChange: %Sc\n Birth: %SB";

enum Form {
    Plain,
    Mac(String),
    Linux(String, bool),
}

fn usage() -> i32 {
    println!("usage: stat [-FLnq] [-f format | -l | -r | -s | -x] [-t timefmt] [file ...]");
    println!("       stat [-L] -c format | --printf=format file ...");
    1
}

pub fn stat(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let (mut follow, mut no_line, mut quiet, mut marked) = (false, false, false, false);
    let (mut way, mut format, mut times): (Option<char>, String, Option<String>) = (None, String::new(), None);
    let mut linux_form: Option<(String, bool)> = None;
    let mut files: Vec<String> = Vec::new();
    // The long words are Linux's; the rest is letters.
    let mut short: Vec<String> = Vec::new();
    let mut words = a.iter();
    while let Some(w) = words.next() {
        let Some(long) = w.strip_prefix("--").filter(|l| !l.is_empty()) else {
            short.push(w.clone());
            if w == "--" {
                short.extend(words.by_ref().cloned());
            }
            continue;
        };
        let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v.to_string())));
        match name {
            "dereference" => follow = true,
            "format" | "printf" => match value.or_else(|| words.next().cloned()) {
                Some(v) => linux_form = Some((v, name == "printf")),
                None => {
                    usage_error("stat", &format!("option '--{name}' requires an argument"));
                    return 1;
                }
            },
            _ => {
                usage_error("stat", &format!("unrecognized option '--{name}'"));
                return 1;
            }
        }
    }
    let mut words = Words::new(&short);
    loop {
        match words.word() {
            Word::End => break,
            Word::Plain(w) => files.push(w.to_string()),
            Word::Letter('L') => follow = true,
            Word::Letter('n') => no_line = true,
            Word::Letter('q') => quiet = true,
            Word::Letter('F') => marked = true,
            Word::Letter(l @ ('l' | 'r' | 's' | 'x' | 'f')) => {
                if let Some(before) = way {
                    println!("stat: can't use format '{before}' with '{l}'");
                    return 1;
                }
                way = Some(l);
                if l == 'f' {
                    let Some(v) = words.value() else {
                        println!("stat: option requires an argument -- f");
                        return usage();
                    };
                    format = v.to_string();
                }
            }
            Word::Letter(l @ ('c' | 't')) => {
                let Some(v) = words.value() else {
                    println!("stat: option requires an argument -- {l}");
                    return usage();
                };
                if l == 'c' { linux_form = Some((v.to_string(), false)) } else { times = Some(v.to_string()) }
            }
            Word::Letter(other) => {
                println!("stat: illegal option -- {other}");
                return usage();
            }
        }
    }
    files.extend(words.left().iter().cloned());
    if let Some(other) = way.filter(|w| marked && *w != 'l') {
        println!("stat: can't use format '{other}' with -F");
        return 1;
    }
    let form = match (linux_form, way) {
        (Some((f, e)), _) => Form::Linux(f, e),
        (None, Some('f')) => Form::Mac(format),
        (None, Some('l')) if !marked => Form::Mac(LIST.to_string()),
        (None, Some('r')) => Form::Mac(RAW.to_string()),
        (None, Some('s')) => Form::Mac(SHELL.to_string()),
        (None, Some('x')) => Form::Mac(BLOCK.to_string()),
        _ if marked => Form::Mac(LIST_MARKED.to_string()),
        _ if times.is_some() => Form::Mac(SHORT.to_string()),
        _ => Form::Plain,
    };
    if files.is_empty() {
        usage_error("stat", "missing operand");
        return 1;
    }
    let times = times.unwrap_or_else(|| if way == Some('x') { "%a %b %e %H:%M:%S %Y" } else { "%b %e %H:%M:%S %Y" }.to_string());
    let (mut status, mut text) = (0, String::new());
    for (i, op) in files.iter().enumerate() {
        let f = match File::find(ctx, op, follow, matches!(form, Form::Linux(..))) {
            Ok(f) => f,
            Err(e) => {
                match form {
                    _ if quiet => {}
                    Form::Mac(_) => println!("stat: {op}: stat: {}", e.text()),
                    _ => println!("stat: cannot statx '{op}': {}", e.text()),
                }
                status = 1;
                continue;
            }
        };
        match &form {
            Form::Plain => status |= plain_stat(ctx, op, follow, &mut text),
            Form::Linux(format, escapes) => {
                linux(&mut text, &f, format, *escapes);
                if !escapes {
                    text.push('\n');
                }
            }
            Form::Mac(format) => {
                if let Err(bad) = mac(&mut text, &f, format, &times, i + 1) {
                    ctx.emit(out, text.as_bytes());
                    println!("stat: {bad}: bad format");
                    return 1;
                }
                if !no_line {
                    text.push('\n');
                }
            }
        }
    }
    ctx.emit(out, text.as_bytes());
    ctx.end(status)
}
