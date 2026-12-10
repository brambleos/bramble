use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use crate::sha512;

const MAGIC: &[u8; 8] = b"BRAMBLE\0";
const VERSION: u16 = 1;
const FILES: u16 = 2;
const FILES_MAX: usize = 100_000;
const PATH_MAX: usize = 1024;
const HEADER: usize = 96;
const RESERVED: Range<usize> = 80..HEADER;
const HASH: usize = 64;
const SEGMENT: usize = 32;
const RELOC: usize = 8;
const PAGE: u64 = 4096;
const IMAGE_MAX: u64 = 64 << 20;
const STACK_MIN: u64 = 16 << 10;
const STACK_MAX: u64 = 8 << 20;
pub const MANIFEST_MAX: u64 = 128 << 10;
const PHNUM_MAX: u16 = 64;
const PHENT: u64 = 56;
const SEGMENTS_MAX: u64 = 16;
const RELOCS_MAX: u64 = 1_000_000;
pub const READ: u32 = 1;
pub const WRITE: u32 = 2;
pub const EXECUTE: u32 = 4;
const PERMISSIONS: [&str; 6] = ["home", "drives", "network", "window", "accounts", "shell"];
const KEYS: [&str; 10] = ["name", "version", "permissions", "title", "opens", "instances", "icon", "launchpad", "group", "removable"];

pub struct Segment {
    pub file: Range<usize>,
    pub at: u64,
    pub size: u64,
    pub flags: u32,
}

impl Segment {
    pub fn pages(&self) -> Range<u64> {
        self.at..(self.at + self.size).next_multiple_of(PAGE)
    }
}

pub const PERM_HOME: u32 = 1;
pub const PERM_DRIVES: u32 = 2;
pub const PERM_NETWORK: u32 = 4;
pub const PERM_WINDOW: u32 = 8;
pub const PERM_ACCOUNTS: u32 = 16;
pub const PERM_SHELL: u32 = 32;
pub const PERM_PROGRAM: u32 = PERM_HOME | PERM_DRIVES | PERM_SHELL;
pub const PERM_SERVER: u32 = 1 << 29;
pub const PERM_SYSTEM: u32 = 1 << 30;
pub const PERM_SEALED: u32 = 1 << 31;

pub struct App<'a> {
    pub entry: u64,
    pub image_size: u64,
    pub stack_size: u64,
    pub phdr: u64,
    pub phnum: u16,
    pub permissions: u32,
    pub segments: Vec<Segment>,
    pub interp: Option<Interp>,
    relocs: &'a [u8],
    rela_base: Option<u64>,
}

pub struct Interp {
    pub file: Vec<u8>,
    pub segments: Vec<Segment>,
    pub image_size: u64,
    pub entry: u64,
}

pub enum Reloc {
    Add(u64),
    Set(u64, u64),
}

impl Reloc {
    pub fn at(&self) -> u64 {
        match *self {
            Reloc::Add(at) | Reloc::Set(at, _) => at,
        }
    }
}

impl App<'_> {
    pub fn relocs(&self) -> impl Iterator<Item = Reloc> + '_ {
        let base = self.rela_base;
        let step = if base.is_some() { ELF_RELA } else { RELOC };
        self.relocs.chunks_exact(step).filter_map(move |r| match base {
            None => Some(Reloc::Add(u64_at(r, 0))),
            Some(_) if u32_at(r, 8) == R_AARCH64_NONE => None,
            Some(b) => Some(Reloc::Set(u64_at(r, 0).wrapping_sub(b), u64_at(r, 16).wrapping_sub(b))),
        })
    }
}

pub fn open(file: &[u8], elf_permissions: u32) -> Result<App<'_>, String> {
    if file.starts_with(ELF_MAGIC) { parse_elf(file, elf_permissions, false) } else { parse(file) }
}

pub fn open_program<'a>(file: &'a [u8], elf_permissions: u32, path: &str) -> Result<App<'a>, String> {
    if path == LDSO && file.starts_with(ELF_MAGIC) { parse_elf(file, elf_permissions, true) } else { open(file, elf_permissions) }
}

pub const LDSO: &str = "/lib/ld-musl-aarch64.so.1";
const LIBRARIES: [&str; 2] = ["/lib/", "/usr/lib/"];
const INTERP_MAX: usize = 256;
const TEXTREL: &str = "it has text relocations, which would make its code writable; rebuild it with -fPIC";

fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn system_library(path: &str) -> bool {
    LIBRARIES.iter().any(|d| path.starts_with(d)) && !path.split('/').any(|c| c == "." || c == "..")
}

pub fn library_allowed(path: &str, exe: &str) -> bool {
    system_library(path) || (!folder(exe).is_empty() && folder(path) == folder(exe))
}

pub fn set_id(path: &str) -> bool {
    crate::vfs::with(|fs| fs.resolve(crate::vfs::ROOT, path).ok().and_then(|id| fs.node(id))).flatten().is_some_and(|n| n.mode & 0o6000 != 0)
}

pub fn program_path(real: &str, argv: &[String], cwd: &str) -> String {
    if real != LDSO {
        return String::from(real);
    }
    let mut list = argv.first().is_some_and(|a| a.ends_with("ldd"));
    let mut rest = argv.iter().skip(1).map(String::as_str);
    let target = loop {
        match rest.next() {
            Some("--") => break rest.next(),
            Some("--list") => list = true,
            Some("--library-path" | "--preload" | "--argv0") => {
                rest.next();
            }
            Some(a) if a.starts_with("--") => {}
            other => break other,
        }
    };
    let Some(target) = target.filter(|_| list) else { return String::from(real) };
    crate::vfs::with(|fs| {
        let at = fs.resolve(crate::vfs::ROOT, cwd).ok()?;
        fs.resolve(at, target).ok().map(|id| fs.path(id))
    })
    .flatten()
    .unwrap_or_else(|| String::from(real))
}

pub fn text_relocations(read: &mut dyn FnMut(u64, usize) -> Option<Vec<u8>>) -> bool {
    let Some(head) = read(0, 64).filter(|h| h.starts_with(ELF_MAGIC) && h[4] == 2 && h[5] == 1) else { return false };
    let (phoff, phnum) = (u64_at(&head, 32), u16_at(&head, 56) as usize);
    if u16_at(&head, 54) as u64 != PHENT || phnum > PHNUM_MAX as usize {
        return false;
    }
    let Some(table) = read(phoff, phnum * PHENT as usize) else { return false };
    let Some(d) = table.as_chunks::<{ PHENT as usize }>().0.iter().find(|h| u32_at(*h, 0) == PT_DYNAMIC) else { return false };
    let (offset, size) = (u64_at(d, 8), u64_at(d, 32));
    if size > DYNAMIC_MAX {
        return false;
    }
    read(offset, size as usize).is_some_and(|entries| textrel(&entries))
}

fn textrel(entries: &[u8]) -> bool {
    for e in entries.as_chunks::<16>().0 {
        match (u64_at(e, 0), u64_at(e, 8)) {
            (DT_NULL, _) => return false,
            (DT_TEXTREL, _) => return true,
            (DT_FLAGS, value) if value & DF_TEXTREL != 0 => return true,
            _ => {}
        }
    }
    false
}

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELF_RELA: usize = 24;
const ELF_STACK: u64 = 8 << 20;
const ET_DYN: u16 = 3;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
const PT_GNU_STACK: u32 = 0x6474_e551;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_REL: u64 = 17;
const DT_TEXTREL: u64 = 22;
const DT_RELRSZ: u64 = 35;
const DT_FLAGS: u64 = 30;
const DF_TEXTREL: u64 = 4;
const R_AARCH64_NONE: u32 = 0;
const R_AARCH64_RELATIVE: u32 = 1027;
const DYNAMIC_MAX: u64 = 64 << 10;

struct Header {
    kind: u32,
    flags: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
}

fn elf_err(why: &str) -> String {
    format!("cannot run this ELF program: {why}")
}

struct Layout {
    headers: Vec<Header>,
    base: u64,
    phoff: u64,
    table: u64,
    segments: Vec<Segment>,
    image_size: u64,
}

fn layout(file: &[u8]) -> Result<Layout, String> {
    if file.len() < 64 || file[4] != 2 || file[5] != 1 || file[6] != 1 {
        return Err(elf_err("it is not a 64-bit little-endian ELF file"));
    }
    if u16_at(file, 18) != EM_AARCH64 {
        return Err(elf_err("it is not built for arm64 (aarch64)"));
    }
    if u16_at(file, 16) != ET_DYN {
        return Err(elf_err("it is not position-independent; link it with -static-pie"));
    }
    let (phoff, phentsize, phnum) = (u64_at(file, 32), u16_at(file, 54) as u64, u16_at(file, 56));
    if phentsize != PHENT || phnum == 0 || phnum > PHNUM_MAX {
        return Err(elf_err("bad program headers"));
    }
    let table = phoff.checked_add(phnum as u64 * PHENT).filter(|&end| end <= file.len() as u64).ok_or_else(|| elf_err("program headers outside the file"))?;
    let headers: Vec<Header> = headers(&file[phoff as usize..table as usize]);
    let loads: Vec<&Header> = headers.iter().filter(|h| h.kind == PT_LOAD && h.memsz > 0).collect();
    if loads.is_empty() || loads.len() as u64 > SEGMENTS_MAX {
        return Err(elf_err("it has no loadable segments, or too many"));
    }
    let base = loads.iter().map(|h| h.vaddr).min().unwrap() & !(PAGE - 1);
    let mut segments: Vec<Segment> = Vec::with_capacity(loads.len());
    let mut image_size = 0u64;
    for (i, h) in loads.iter().enumerate() {
        if h.filesz > h.memsz || h.vaddr % PAGE != h.offset % PAGE {
            return Err(elf_err(&format!("segment {i} is malformed")));
        }
        let delta = h.vaddr % PAGE;
        let at = h.vaddr - base - delta;
        let size = h.memsz.checked_add(delta).ok_or_else(|| elf_err(&format!("segment {i} is malformed")))?;
        let start = h.offset - delta;
        let file_end = h.offset.checked_add(h.filesz).filter(|&e| e <= file.len() as u64).ok_or_else(|| elf_err(&format!("segment {i} runs past the end of the file")))?;
        let end = at.checked_add(size).filter(|&e| e <= IMAGE_MAX).ok_or_else(|| elf_err("it is larger than 64 MiB"))?;
        let flags = (if h.flags & PF_R != 0 { READ } else { 0 }) | (if h.flags & PF_W != 0 { WRITE } else { 0 }) | (if h.flags & PF_X != 0 { EXECUTE } else { 0 });
        if flags & WRITE != 0 && flags & EXECUTE != 0 {
            return Err(format!("refused (segment {i} is writable and executable)"));
        }
        let s = Segment { file: start as usize..file_end as usize, at, size, flags: flags | READ };
        if let Some(j) = segments.iter().position(|o| o.pages().start < s.pages().end && s.pages().start < o.pages().end) {
            return Err(elf_err(&format!("segments {j} and {i} share a page")));
        }
        image_size = image_size.max(end);
        segments.push(s);
    }
    Ok(Layout { headers, base, phoff, table, segments, image_size: image_size.next_multiple_of(PAGE) })
}

fn headers(table: &[u8]) -> Vec<Header> {
    table
        .as_chunks::<{ PHENT as usize }>()
        .0
        .iter()
        .map(|h| Header { kind: u32_at(h, 0), flags: u32_at(h, 4), offset: u64_at(h, 8), vaddr: u64_at(h, 16), filesz: u64_at(h, 32), memsz: u64_at(h, 40) })
        .collect()
}

fn to_file(headers: &[Header], vaddr: u64, len: u64) -> Option<usize> {
    headers
        .iter()
        .filter(|h| h.kind == PT_LOAD)
        .find(|h| h.vaddr <= vaddr && vaddr.checked_add(len).is_some_and(|e| e <= h.vaddr.saturating_add(h.filesz)))
        .map(|h| (h.offset + vaddr - h.vaddr) as usize)
}

fn dynamic<'f>(file: &'f [u8], headers: &[Header]) -> Result<&'f [u8], String> {
    let Some(d) = headers.iter().find(|h| h.kind == PT_DYNAMIC) else { return Ok(&[]) };
    let at = to_file(headers, d.vaddr, d.filesz).ok_or_else(|| elf_err("its dynamic section is outside the file"))?;
    Ok(&file[at..at + d.filesz as usize])
}

fn interpreter(name: &[u8]) -> Result<Interp, String> {
    let name = name.strip_suffix(&[0]).unwrap_or(name);
    let name = core::str::from_utf8(name).ok().filter(|n| n.len() < INTERP_MAX && !n.contains('\0')).ok_or_else(|| elf_err("the name of its dynamic linker is not a path"))?;
    if !system_library(name) {
        return Err(elf_err(&format!("its dynamic linker {name} is not in /lib or /usr/lib")));
    }
    let found = crate::vfs::with(|fs| {
        let id = fs.resolve(crate::vfs::ROOT, name).ok()?;
        Some((fs.path(id), fs.read(id).ok()?))
    })
    .flatten();
    let Some((real, file)) = found else {
        return Err(elf_err(&format!("it needs the dynamic linker {name}, which is not installed")));
    };
    if !system_library(&real) {
        return Err(elf_err(&format!("its dynamic linker {name} leads to {real}, outside /lib and /usr/lib")));
    }
    let inside = |e: String| format!("{e} (in its dynamic linker {name})");
    let l = layout(&file).map_err(inside)?;
    if l.headers.iter().any(|h| h.kind == PT_INTERP) {
        return Err(inside(elf_err("it names a dynamic linker of its own")));
    }
    if textrel(dynamic(&file, &l.headers).map_err(inside)?) {
        return Err(inside(elf_err(TEXTREL)));
    }
    let entry = u64_at(&file, 24).wrapping_sub(l.base);
    if !entry.is_multiple_of(4) || !l.segments.iter().any(|s| s.flags & EXECUTE != 0 && s.at <= entry && entry < s.at + s.size) {
        return Err(inside(damaged(&format!("entry point {entry:#x} is not in an execute segment"))));
    }
    Ok(Interp { segments: l.segments, image_size: l.image_size, entry, file })
}

fn parse_elf(file: &[u8], permissions: u32, linker: bool) -> Result<App<'_>, String> {
    let Layout { headers, base, phoff, table, segments, image_size } = layout(file)?;
    let phnum = u16_at(file, 56);
    let phdr = match headers.iter().find(|h| h.kind == PT_PHDR) {
        Some(h) => h.vaddr.wrapping_sub(base),
        None => headers
            .iter()
            .find(|h| h.kind == PT_LOAD && h.memsz > 0 && h.offset <= phoff && table <= h.offset.saturating_add(h.filesz))
            .map(|h| h.vaddr + phoff - h.offset - base)
            .ok_or_else(|| elf_err("its program headers are not loaded"))?,
    };
    if phdr.checked_add(phnum as u64 * PHENT).is_none_or(|end| end > image_size) {
        return Err(elf_err("its program headers are outside the image"));
    }
    let stack_size = headers.iter().find(|h| h.kind == PT_GNU_STACK).map(|h| h.memsz).filter(|&s| s > 0).unwrap_or(ELF_STACK).next_multiple_of(PAGE).clamp(STACK_MIN, STACK_MAX);
    let interp = match headers.iter().find(|h| h.kind == PT_INTERP) {
        Some(h) if !linker => {
            let at = h.offset as usize;
            let name = at.checked_add(h.filesz as usize).and_then(|end| file.get(at..end)).ok_or_else(|| elf_err("the name of its dynamic linker is outside the file"))?;
            Some(interpreter(name)?)
        }
        Some(_) => return Err(elf_err("it names a dynamic linker of its own")),
        None => None,
    };
    let dynamic_program = interp.is_some() || linker;
    let mut relocs: &[u8] = &[];
    let (mut rela, mut relasz, mut relaent) = (None, 0u64, ELF_RELA as u64);
    for e in dynamic(file, &headers)?.as_chunks::<16>().0 {
        let (tag, value) = (u64_at(e, 0), u64_at(e, 8));
        match tag {
            DT_NULL => break,
            DT_TEXTREL => return Err(elf_err(TEXTREL)),
            DT_FLAGS if value & DF_TEXTREL != 0 => return Err(elf_err(TEXTREL)),
            _ if dynamic_program => {}
            DT_NEEDED => return Err(elf_err("it needs shared libraries but names no dynamic linker; link it with -static-pie")),
            DT_REL | DT_RELRSZ => return Err(elf_err("it uses REL or RELR relocations, which are not supported")),
            DT_RELA => rela = Some(value),
            DT_RELASZ => relasz = value,
            DT_RELAENT => relaent = value,
            _ => {}
        }
    }
    if let Some(rela) = rela.filter(|_| relasz > 0) {
        if relaent != ELF_RELA as u64 || relasz % ELF_RELA as u64 != 0 || relasz / ELF_RELA as u64 > RELOCS_MAX {
            return Err(elf_err("bad relocation table"));
        }
        let at = to_file(&headers, rela, relasz).ok_or_else(|| elf_err("its relocation table is outside the file"))?;
        relocs = &file[at..at + relasz as usize];
        for (i, r) in relocs.as_chunks::<ELF_RELA>().0.iter().enumerate() {
            let kind = u32_at(r, 8);
            if kind != R_AARCH64_RELATIVE && kind != R_AARCH64_NONE {
                return Err(elf_err(&format!("relocation {i} has type {kind}; only R_AARCH64_RELATIVE is supported")));
            }
        }
    }
    let app = App { entry: u64_at(file, 24).wrapping_sub(base), image_size, stack_size, phdr, phnum, permissions, segments, interp, relocs, rela_base: Some(base) };
    check_entry(&app)?;
    check_relocs(&app)?;
    Ok(app)
}

fn image_interp(file: &[u8], segments: &[Segment], phdr: u64, phnum: u16) -> Result<Option<Interp>, String> {
    let bytes = |at: u64, len: u64| {
        segments
            .iter()
            .find(|s| s.at <= at && at.checked_add(len).is_some_and(|e| e <= s.at + s.file.len() as u64))
            .map(|s| &file[s.file.start + (at - s.at) as usize..][..len as usize])
    };
    let Some(table) = bytes(phdr, phnum as u64 * PHENT) else { return Ok(None) };
    let headers = headers(table);
    let Some(i) = headers.iter().find(|h| h.kind == PT_INTERP) else { return Ok(None) };
    let base = headers.iter().find(|h| h.kind == PT_PHDR).map(|h| h.vaddr.wrapping_sub(phdr)).ok_or_else(|| damaged("it names a dynamic linker but has no PT_PHDR"))?;
    let name = bytes(i.vaddr.wrapping_sub(base), i.filesz).ok_or_else(|| damaged("the name of its dynamic linker is outside the image"))?;
    if let Some(d) = headers.iter().find(|h| h.kind == PT_DYNAMIC)
        && bytes(d.vaddr.wrapping_sub(base), d.filesz).is_some_and(textrel)
    {
        return Err(elf_err(TEXTREL));
    }
    interpreter(name).map(Some)
}

fn u16_at(d: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(d[at..at + 2].try_into().unwrap())
}

fn u32_at(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap())
}

fn u64_at(d: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}

fn damaged(why: &str) -> String {
    format!("damaged ({why})")
}

fn region(body: usize, at: u64, count: u64, size: u64, what: &str) -> Result<Range<usize>, String> {
    let end = count.checked_mul(size).and_then(|len| at.checked_add(len));
    match end {
        Some(end) if at >= HEADER as u64 && end <= body as u64 => Ok(at as usize..end as usize),
        _ => Err(damaged(&format!("the {what} is outside the file"))),
    }
}

pub struct Entry {
    pub path: String,
    pub mode: u16,
    pub data: Range<usize>,
}

pub struct Tree {
    pub name: String,
    pub version: String,
    pub depends: Vec<String>,
    pub entries: Vec<Entry>,
}

pub fn is_tree(file: &[u8]) -> bool {
    file.len() >= HEADER && file.starts_with(MAGIC) && u16_at(file, 8) == FILES
}

fn tree_path(p: &str) -> bool {
    p.len() <= PATH_MAX && p.starts_with("usr/") && p.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && c.len() <= 255 && !c.chars().any(char::is_control))
}

pub fn tree(file: &[u8]) -> Result<Tree, String> {
    let body = check_header(file, FILES)?;
    if file[24..44].iter().any(|&b| b != 0) || file[68..HEADER].iter().any(|&b| b != 0) {
        return Err(damaged("bad header"));
    }
    let manifest_len = u32_at(file, 48) as u64;
    if manifest_len > MANIFEST_MAX {
        return Err(damaged("the manifest is over 128 KiB"));
    }
    let manifest = region(body, u32_at(file, 44) as u64, manifest_len, 1, "manifest")?;
    let list = region(body, u32_at(file, 52) as u64, u32_at(file, 56) as u64, 1, "file list")?;
    let data = region(body, u32_at(file, 60) as u64, u32_at(file, 64) as u64, 1, "file data")?;
    let text = core::str::from_utf8(&file[manifest]).map_err(|_| damaged("the manifest is not UTF-8"))?;
    let (mut name, mut version, mut kind, mut depends) = (None, None, None, None);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((key, value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
            return Err(damaged(&format!("manifest line '{line}' is not key = value")));
        };
        let slot = match key {
            "name" => &mut name,
            "version" => &mut version,
            "kind" => &mut kind,
            "depends" => &mut depends,
            _ => return Err(damaged(&format!("unknown manifest key '{key}'"))),
        };
        if slot.replace(String::from(value)).is_some() {
            return Err(damaged(&format!("manifest key '{key}' appears twice")));
        }
    }
    let (Some(name), Some(version)) = (name.filter(|n| !n.is_empty()), version.filter(|v| !v.is_empty())) else {
        return Err(damaged("the manifest needs a name and a version"));
    };
    if kind.as_deref() != Some("files") {
        return Err(damaged("the manifest needs kind = files"));
    }
    let depends: Vec<String> = depends.unwrap_or_default().split(',').map(str::trim).filter(|d| !d.is_empty()).map(String::from).collect();
    let list = core::str::from_utf8(&file[list]).map_err(|_| damaged("the file list is not UTF-8"))?;
    let mut entries: Vec<Entry> = Vec::new();
    let mut at = data.start;
    for line in list.lines() {
        let mut f = line.splitn(3, ' ');
        let mode = f.next().and_then(|m| u16::from_str_radix(m, 8).ok()).filter(|&m| m == 0o644 || m == 0o755);
        let size = f.next().and_then(|s| s.parse::<usize>().ok());
        let path = f.next().filter(|p| tree_path(p));
        let (Some(mode), Some(size), Some(path)) = (mode, size, path) else {
            return Err(damaged(&format!("file list line '{line}' is not MODE SIZE usr/PATH")));
        };
        let end = at.checked_add(size).filter(|&e| e <= data.end).ok_or_else(|| damaged(&format!("{path} runs past the file data")))?;
        if entries.len() == FILES_MAX {
            return Err(damaged("too many files"));
        }
        entries.push(Entry { path: String::from(path), mode, data: at..end });
        at = end;
    }
    if at != data.end || entries.is_empty() {
        return Err(damaged("the file list does not match the file data"));
    }
    let mut paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    paths.sort_unstable();
    for pair in paths.windows(2) {
        if pair[0] == pair[1] {
            return Err(damaged(&format!("{} is listed twice", pair[0])));
        }
    }
    for p in &paths {
        if let Some(dir) = p.match_indices('/').map(|(i, _)| &p[..i]).find(|d| paths.binary_search(d).is_ok()) {
            return Err(damaged(&format!("{dir} is listed as both a file and a folder")));
        }
    }
    Ok(Tree { name, version, depends, entries })
}

pub fn parse(file: &[u8]) -> Result<App<'_>, String> {
    let body = check_header(file, VERSION)?;
    let image_size = u64_at(file, 32);
    if image_size == 0 || image_size > IMAGE_MAX || !image_size.is_multiple_of(PAGE) {
        return Err(damaged(&format!("image size {image_size:#x} is not a page multiple up to 64 MiB")));
    }
    let stack_size = u32_at(file, 40) as u64;
    if !(STACK_MIN..=STACK_MAX).contains(&stack_size) || !stack_size.is_multiple_of(PAGE) {
        return Err(damaged(&format!("stack size {stack_size:#x} is not a page multiple from 16 KiB to 8 MiB")));
    }
    let manifest_len = u32_at(file, 48) as u64;
    if manifest_len > MANIFEST_MAX {
        return Err(damaged("the manifest is over 128 KiB"));
    }
    let manifest_at = region(body, u32_at(file, 44) as u64, manifest_len, 1, "manifest")?;
    manifest(&file[manifest_at.clone()])?;
    let count = u32_at(file, 56) as u64;
    if count == 0 || count > SEGMENTS_MAX {
        return Err(damaged(&format!("{count} segments, expected 1 to {SEGMENTS_MAX}")));
    }
    let table = region(body, u32_at(file, 52) as u64, count, SEGMENT as u64, "segment table")?;
    let relocs_len = u32_at(file, 64) as u64;
    if relocs_len > RELOCS_MAX {
        return Err(damaged(&format!("{relocs_len} relocations, the most is {RELOCS_MAX}")));
    }
    let relocs = region(body, u32_at(file, 60) as u64, relocs_len, RELOC as u64, "relocation table")?;
    let phnum = u32_at(file, 68);
    if phnum == 0 || phnum > PHNUM_MAX as u32 {
        return Err(damaged(&format!("{phnum} program headers, expected 1 to {PHNUM_MAX}")));
    }
    let phnum = phnum as u16;
    let phdr = u64_at(file, 72);
    if phdr >= image_size || phdr.checked_add(phnum as u64 * PHENT).is_none_or(|end| end > image_size) {
        return Err(damaged(&format!("program header {phdr:#x} is outside the image")));
    }
    let segments = segments(&file[table], body, image_size)?;
    let interp = image_interp(file, &segments, phdr, phnum)?;
    if interp.is_some() && !relocs.is_empty() {
        return Err(damaged("a program with a dynamic linker carries relocations for the kernel"));
    }
    let app = App {
        entry: u64_at(file, 24),
        image_size,
        stack_size,
        phdr,
        phnum,
        permissions: permission_bits(&file[manifest_at])?,
        segments,
        interp,
        relocs: &file[relocs],
        rela_base: None,
    };
    check_entry(&app)?;
    check_relocs(&app)?;
    Ok(app)
}

pub fn manifest_head(path: &str) -> Option<Vec<u8>> {
    crate::vfs::with(|fs| {
        let id = fs.resolve(crate::vfs::ROOT, path).ok()?;
        let mut head = alloc::vec![0u8; HEADER];
        let n = fs.read_at(id, 0, &mut head).ok()?;
        if n < HEADER {
            head.truncate(n);
            return Some(head);
        }
        let end = (u32_at(&head, 44) as usize).saturating_add(u32_at(&head, 48) as usize).clamp(HEADER, HEADER + MANIFEST_MAX as usize);
        head.resize(end, 0);
        let n = fs.read_at(id, 0, &mut head).ok()?;
        head.truncate(n);
        Some(head)
    })?
}

pub fn manifest_value(file: &[u8], key: &str) -> Option<String> {
    if file.len() < HEADER {
        return None;
    }
    let at = u32_at(file, 44) as usize;
    let len = u32_at(file, 48) as usize;
    let text = core::str::from_utf8(file.get(at..at.checked_add(len)?)?).ok()?;
    text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == key).map(|(_, v)| String::from(v.trim()))
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(text.len() / 4 * 3).ok()?;
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let quads = text.as_chunks::<4>().0;
    for (i, q) in quads.iter().enumerate() {
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && i + 1 != quads.len()) {
            return None;
        }
        let mut v = 0u32;
        for &c in &q[..4 - pad] {
            v = v << 6 | value(c)? as u32;
        }
        v <<= 6 * pad as u32;
        out.extend_from_slice(&v.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

pub fn icon_png(file: &[u8]) -> Option<Vec<u8>> {
    manifest_value(file, "icon").and_then(|v| unbase64(&v))
}

pub fn group_name(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= 32 && !value.contains(['|', ';', ',', '=', '\n', '\r'])
}

pub fn display_name(file: &[u8], path: &str) -> String {
    if let Some(t) = manifest_value(file, "title").filter(|t| !t.is_empty()) {
        return t;
    }
    let base = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".app");
    let mut c = base.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::from("App"),
    }
}

fn check_header(file: &[u8], want: u16) -> Result<usize, String> {
    if file.len() < MAGIC.len() || &file[..MAGIC.len()] != MAGIC {
        return Err("not a Bramble app".into());
    }
    if file.len() < HEADER + HASH {
        return Err(damaged(&format!("truncated: only {} bytes", file.len())));
    }
    let version = u16_at(file, 8);
    if version == FILES && want == VERSION {
        return Err(String::from("a package of files for pkg to install, not an app"));
    }
    if version != want {
        return Err(format!("format version {version} is not supported (this Bramble runs version {want})"));
    }
    let flags = u16_at(file, 10);
    if flags != 0 {
        return Err(format!("unknown flags {flags:#x}"));
    }
    if u32_at(file, 12) as usize != HEADER || file[RESERVED].iter().any(|&b| b != 0) {
        return Err(damaged("bad header"));
    }
    let size = u64_at(file, 16);
    if size > file.len() as u64 {
        return Err(damaged(&format!("truncated: {} of {size} bytes", file.len())));
    }
    if size < file.len() as u64 {
        return Err(damaged(&format!("{} bytes, the header says {size}", file.len())));
    }
    let body = file.len() - HASH;
    if sha512::digest(&file[..body]) != file[body..] {
        return Err(damaged("hash does not match"));
    }
    Ok(body)
}

fn manifest(text: &[u8]) -> Result<(), String> {
    let text = core::str::from_utf8(text).map_err(|_| damaged("the manifest is not UTF-8"))?;
    let mut seen = [false; KEYS.len()];
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((key, value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
            return Err(damaged(&format!("manifest line '{line}' is not key = value")));
        };
        let Some(slot) = KEYS.iter().position(|&k| k == key) else {
            return Err(damaged(&format!("unknown manifest key '{key}'")));
        };
        if core::mem::replace(&mut seen[slot], true) {
            return Err(damaged(&format!("manifest key '{key}' appears twice")));
        }
        if key == "permissions" {
            permissions(value)?;
        } else if key == "opens" && !value.split(',').all(|e| !e.is_empty() && e.len() <= 10 && e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())) {
            return Err(damaged("manifest key 'opens' must list file extensions"));
        } else if key == "icon" && unbase64(value).is_none_or(|png| !png.starts_with(b"\x89PNG\r\n\x1a\n")) {
            return Err(damaged("manifest key 'icon' must hold a base64 PNG"));
        } else if key == "instances" && value != "one" && value != "many" {
            return Err(damaged("manifest key 'instances' must be one or many"));
        } else if key == "launchpad" && value != "yes" && value != "no" {
            return Err(damaged("manifest key 'launchpad' must be yes or no"));
        } else if key == "removable" && value != "yes" && value != "no" {
            return Err(damaged("manifest key 'removable' must be yes or no"));
        } else if key == "group" && !group_name(value) {
            return Err(damaged("manifest key 'group' must be a short name"));
        } else if value.is_empty() {
            return Err(damaged(&format!("manifest key '{key}' is empty")));
        }
    }
    if !seen[0] || !seen[1] {
        return Err(damaged("the manifest needs a name and a version"));
    }
    Ok(())
}

fn permission_bits(text: &[u8]) -> Result<u32, String> {
    let text = core::str::from_utf8(text).map_err(|_| damaged("the manifest is not UTF-8"))?;
    let mut bits = 0;
    for line in text.lines().map(str::trim) {
        if let Some((key, value)) = line.split_once('=')
            && key.trim() == "permissions"
        {
            for name in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
                bits |= match name {
                    "home" => PERM_HOME,
                    "drives" => PERM_DRIVES,
                    "network" => PERM_NETWORK,
                    "window" => PERM_WINDOW,
                    "accounts" => PERM_ACCOUNTS,
                    "shell" => PERM_SHELL,
                    _ => 0,
                };
            }
        }
    }
    Ok(bits)
}

fn permissions(list: &str) -> Result<(), String> {
    match list.split(',').map(str::trim).find(|p| !p.is_empty() && !PERMISSIONS.contains(p)) {
        Some(p) => Err(damaged(&format!("unknown permission '{p}'"))),
        None => Ok(()),
    }
}

fn segments(table: &[u8], body: usize, image_size: u64) -> Result<Vec<Segment>, String> {
    let mut out: Vec<Segment> = Vec::with_capacity(table.len() / SEGMENT);
    for (i, row) in table.as_chunks::<SEGMENT>().0.iter().enumerate() {
        let s = segment(row, i, body, image_size)?;
        if let Some(j) = out.iter().position(|o| o.pages().start < s.pages().end && s.pages().start < o.pages().end) {
            return Err(damaged(&format!("segments {j} and {i} overlap")));
        }
        out.push(s);
    }
    Ok(out)
}

fn segment(row: &[u8], i: usize, body: usize, image_size: u64) -> Result<Segment, String> {
    let (offset, file_size, flags) = (u64_at(row, 0), u32_at(row, 8) as u64, u32_at(row, 12));
    let (at, size) = (u64_at(row, 16), u64_at(row, 24));
    if flags == 0 || flags & !(READ | WRITE | EXECUTE) != 0 {
        return Err(damaged(&format!("segment {i} has flags {flags:#x}")));
    }
    if flags & WRITE != 0 && flags & EXECUTE != 0 {
        return Err(format!("refused (segment {i} is writable and executable)"));
    }
    if !at.is_multiple_of(PAGE) || size == 0 || size < file_size || at.checked_add(size).is_none_or(|end| end > image_size) {
        return Err(damaged(&format!("segment {i} does not fit in the image")));
    }
    let file = region(body, offset, file_size, 1, &format!("data of segment {i}"))?;
    Ok(Segment { file, at, size, flags })
}

fn executable(app: &App, at: u64) -> Option<bool> {
    app.segments.iter().find(|s| s.at <= at && at < s.at + s.size).map(|s| s.flags & EXECUTE != 0)
}

fn check_entry(app: &App) -> Result<(), String> {
    if app.entry.is_multiple_of(4) && executable(app, app.entry) == Some(true) {
        Ok(())
    } else {
        Err(damaged(&format!("entry point {:#x} is not in an execute segment", app.entry)))
    }
}

fn check_relocs(app: &App) -> Result<(), String> {
    for (i, at) in app.relocs().map(|r| r.at()).enumerate() {
        if !at.is_multiple_of(RELOC as u64) || at.checked_add(RELOC as u64).is_none_or(|end| end > app.image_size) {
            return Err(damaged(&format!("relocation {i} at {at:#x} is outside the image")));
        }
        match executable(app, at) {
            Some(false) => {}
            Some(true) => return Err(format!("refused (relocation {i} at {at:#x} is in an execute segment)")),
            None => return Err(damaged(&format!("relocation {i} at {at:#x} is outside every segment"))),
        }
    }
    Ok(())
}
