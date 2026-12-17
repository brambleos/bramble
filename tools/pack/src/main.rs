mod elf;
#[path = "../../../src/sha512.rs"]
mod sha512;

use std::process::ExitCode;

use elf::{Elf, PF_R, PF_W, PF_X};

const USAGE: &str = "usage: pack INPUT.elf OUTPUT.app --name NAME --version V [--title TITLE] [--permissions a,b] [--opens png,jpg] [--instances one|many] [--launchpad yes|no] [--group NAME] [--removable yes|no] [--icon ICON.png] [--stack SIZE] [--arch aarch64|x86_64]\n       pack --kind files DIR OUTPUT.pkg --name NAME --version V [--depends a,b] [--arch aarch64|x86_64]";
const MAGIC: &[u8; 8] = b"BRAMBLE\0";
const VERSION: u16 = 1;
const FILES_VERSION: u16 = 2;
const FILES_MAX: usize = 100_000;
const PATH_MAX: usize = 1024;
const HEADER: usize = 96;
const SEGMENT: usize = 32;
const PAGE: u64 = 4096;
const IMAGE_MAX: u64 = 256 << 20;
const STACK_MIN: u64 = 16 << 10;
const STACK_MAX: u64 = 8 << 20;
const STACK_DEFAULT: u64 = 64 << 10;
const MANIFEST_MAX: usize = 128 << 10;
const ICON_MAX: usize = 64 << 10;
const SEGMENTS_MAX: usize = 16;
const PHNUM_MAX: u16 = 64;
const RELOCS_MAX: usize = 1_000_000;
const READ: u32 = 1;
const WRITE: u32 = 2;
const EXECUTE: u32 = 4;
const PERMISSIONS: [&str; 7] = ["home", "drives", "network", "window", "accounts", "shell", "jit"];

struct Options {
    input: String,
    output: String,
    name: String,
    version: String,
    title: Option<String>,
    opens: Vec<String>,
    instances: Option<String>,
    launchpad: Option<String>,
    group: Option<String>,
    removable: Option<String>,
    permissions: Vec<String>,
    icon: Option<String>,
    stack: u64,
    kind: Option<String>,
    depends: Vec<String>,
    arch: u16,
}

struct Segment {
    at: u64,
    size: u64,
    flags: u32,
    data: Vec<u8>,
}

fn size(text: &str) -> Option<u64> {
    let (digits, shift) = match text.chars().last()? {
        'k' | 'K' => (&text[..text.len() - 1], 10),
        'm' | 'M' => (&text[..text.len() - 1], 20),
        _ => (text, 0),
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

fn arch_of(value: &str) -> Result<u16, String> {
    match value {
        "aarch64" => Ok(elf::EM_AARCH64),
        "x86_64" => Ok(elf::EM_X86_64),
        other => Err(format!("--arch must be aarch64 or x86_64, got {other}")),
    }
}

fn default_arch() -> Result<u16, String> {
    match std::env::var("PACK_ARCH").as_deref() {
        Ok("aarch64") => Ok(elf::EM_AARCH64),
        Ok("x86_64") => Ok(elf::EM_X86_64),
        Ok(other) => Err(format!("PACK_ARCH must be aarch64 or x86_64, got {other}")),
        Err(_) => Ok(elf::EM_AARCH64),
    }
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut files = Vec::new();
    let (mut name, mut version, mut permissions, mut stack, mut title) = (None, None, Vec::new(), STACK_DEFAULT, None);
    let (mut opens, mut instances, mut icon, mut launchpad, mut group) = (Vec::new(), None, None, None, None);
    let (mut removable, mut kind, mut depends) = (None, None, Vec::new());
    let mut arch = default_arch()?;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if !arg.starts_with("--") {
            files.push(arg.clone());
            continue;
        }
        let value = it.next().ok_or_else(|| format!("{arg} needs a value"))?;
        match arg.as_str() {
            "--name" => name = Some(value.clone()),
            "--version" => version = Some(value.clone()),
            "--title" => title = Some(value.clone()),
            "--opens" => opens = value.split(',').map(|p| p.trim().trim_start_matches('.').to_ascii_lowercase()).filter(|p| !p.is_empty()).collect(),
            "--instances" => instances = Some(value.clone()),
            "--launchpad" => launchpad = Some(value.clone()),
            "--group" => group = Some(value.clone()),
            "--removable" => removable = Some(value.clone()),
            "--kind" => kind = Some(value.clone()),
            "--depends" => depends = value.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect(),
            "--icon" => icon = Some(value.clone()),
            "--permissions" => permissions = value.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect(),
            "--stack" => stack = size(value).ok_or_else(|| format!("--stack {value} is not a size"))?,
            "--arch" => arch = arch_of(value)?,
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    let [input, output] = <[String; 2]>::try_from(files).map_err(|_| USAGE.to_string())?;
    let name = name.ok_or("--name is required")?;
    let version = version.ok_or("--version is required")?;
    Ok(Options { input, output, name, version, title, opens, instances, launchpad, group, removable, permissions, icon, stack, kind, depends, arch })
}

fn manifest(o: &Options) -> Result<String, String> {
    let title = o.title.clone().unwrap_or_default();
    for (key, value) in [("name", &o.name), ("version", &o.version), ("title", &title)] {
        if key == "title" && value.is_empty() {
            continue;
        }
        if value.trim().is_empty() || value.trim() != value || value.contains(['\n', '\r', '=']) {
            return Err(format!("--{key} must be one line of text without '=' or outer spaces"));
        }
    }
    if let Some(p) = o.permissions.iter().find(|p| !PERMISSIONS.contains(&p.as_str())) {
        return Err(format!("unknown permission '{p}' (known: {})", PERMISSIONS.join(", ")));
    }
    let mut text = format!("name = {}\nversion = {}\n", o.name, o.version);
    // The machine the package runs on: aarch64 is every package published
    // before the key existed, so it stays out of the manifest.
    if o.arch == elf::EM_X86_64 {
        text += "arch = x86_64\n";
    }
    if !o.permissions.is_empty() {
        text += &format!("permissions = {}\n", o.permissions.join(", "));
    }
    if !title.is_empty() {
        text += &format!("title = {title}\n");
    }
    if let Some(e) = o.opens.iter().find(|e| e.len() > 10 || !e.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())) {
        return Err(format!("--opens: '{e}' is not a file extension"));
    }
    if !o.opens.is_empty() {
        text += &format!("opens = {}\n", o.opens.join(","));
    }
    match o.instances.as_deref() {
        None => {}
        Some(v @ ("one" | "many")) => text += &format!("instances = {v}\n"),
        Some(v) => return Err(format!("--instances must be one or many, not '{v}'")),
    }
    match o.launchpad.as_deref() {
        None => {}
        Some(v @ ("yes" | "no")) => text += &format!("launchpad = {v}\n"),
        Some(v) => return Err(format!("--launchpad must be yes or no, not '{v}'")),
    }
    match o.removable.as_deref() {
        None => {}
        Some(v @ ("yes" | "no")) => text += &format!("removable = {v}\n"),
        Some(v) => return Err(format!("--removable must be yes or no, not '{v}'")),
    }
    if let Some(g) = &o.group {
        if g.trim() != g || g.is_empty() || g.chars().count() > 32 || g.contains(['|', ';', ',', '=', '\n', '\r']) {
            return Err(format!("--group '{g}' must be a name of up to 32 characters without | ; , ="));
        }
        text += &format!("group = {g}\n");
    }
    if let Some(path) = &o.icon {
        let png = std::fs::read(path).map_err(|e| format!("cannot read the icon {path}: {e}"))?;
        if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(format!("the icon {path} is not a PNG"));
        }
        if png.len() > ICON_MAX {
            return Err(format!("the icon {path} is {} KiB; the limit is {} KiB", png.len().div_ceil(1024), ICON_MAX >> 10));
        }
        text += &format!("icon = {}\n", base64(&png));
    }
    if text.len() > MANIFEST_MAX {
        return Err(format!("the manifest is over {MANIFEST_MAX} bytes"));
    }
    Ok(text)
}

fn base64(data: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let v = chunk.iter().enumerate().fold(0u32, |v, (i, &b)| v | (b as u32) << (16 - 8 * i));
        for k in 0..4 {
            out.push(if k <= chunk.len() { B64[(v >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn flags(elf_flags: u32) -> u32 {
    [(PF_R, READ), (PF_W, WRITE), (PF_X, EXECUTE)].iter().filter(|(f, _)| elf_flags & f != 0).fold(0, |a, (_, b)| a | b)
}

fn segments(elf: &Elf, data: &[u8], base: u64) -> Result<Vec<Segment>, String> {
    let mut out: Vec<Segment> = Vec::new();
    for (i, l) in elf.loads.iter().enumerate() {
        let start = l.vaddr & !(PAGE - 1);
        let pad = l.vaddr - start;
        let flags = flags(l.flags);
        if flags & WRITE != 0 && flags & EXECUTE != 0 {
            return Err(format!("PT_LOAD {i} is writable and executable"));
        }
        if let Some(prev) = out.last()
            && prev.at + prev.size.next_multiple_of(PAGE) > start - base
        {
            return Err(format!("PT_LOAD {i} overlaps or shares a page with the one before; link with -z max-page-size=4096"));
        }
        let mut bytes = vec![0; pad as usize];
        bytes.extend_from_slice(&data[l.offset as usize..][..l.filesz as usize]);
        out.push(Segment { at: start - base, size: pad + l.memsz, flags, data: bytes });
    }
    Ok(out)
}

fn relocate(elf: &Elf, base: u64, segments: &mut [Segment]) -> Result<Vec<u64>, String> {
    let mut places = Vec::with_capacity(elf.relocs.len());
    for r in &elf.relocs {
        let at = r.place.wrapping_sub(base);
        let Some(s) = segments.iter_mut().find(|s| s.at <= at && at + 8 <= s.at + s.data.len() as u64) else {
            return Err(format!("a relocation at {:#x} is not in the file data of a segment", r.place));
        };
        if s.flags & EXECUTE != 0 {
            return Err(format!("a relocation at {:#x} is in an execute segment", r.place));
        }
        if at % 8 != 0 {
            return Err(format!("a relocation at {:#x} is not 8-byte aligned", r.place));
        }
        let offset = (at - s.at) as usize;
        s.data[offset..offset + 8].copy_from_slice(&r.addend.wrapping_sub(base).to_le_bytes());
        places.push(at);
    }
    Ok(places)
}

fn check(elf: &Elf, base: u64, segments: &[Segment], relocs: &[u64], stack: u64) -> Result<u64, String> {
    let last = segments.last().unwrap();
    let image = (last.at + last.size).next_multiple_of(PAGE);
    if image > IMAGE_MAX {
        return Err(format!("the image is {} KiB, more than {} KiB", image >> 10, IMAGE_MAX >> 10));
    }
    if !(STACK_MIN..=STACK_MAX).contains(&stack) || !stack.is_multiple_of(PAGE) {
        return Err(format!("the stack must be a multiple of 4 KiB from {} KiB to {} KiB", STACK_MIN >> 10, STACK_MAX >> 10));
    }
    if segments.len() > SEGMENTS_MAX || relocs.len() > RELOCS_MAX {
        return Err(format!("at most {SEGMENTS_MAX} segments and {RELOCS_MAX} relocations"));
    }
    if elf.phdr < base || elf.phdr + elf.phnum as u64 * 56 > base + segments.iter().map(|s| s.at + s.size).max().unwrap() {
        return Err(format!("the program headers at {:#x} are outside its segments", elf.phdr));
    }
    if elf.phnum > PHNUM_MAX {
        return Err(format!("it has {} program headers, more than {PHNUM_MAX}", elf.phnum));
    }
    let entry = elf.entry.wrapping_sub(base);
    if !segments.iter().any(|s| s.flags & EXECUTE != 0 && s.at <= entry && entry < s.at + s.size) {
        return Err(format!("the entry point {:#x} is not in an execute segment", elf.entry));
    }
    Ok(image)
}

fn put(out: &mut [u8], at: usize, bytes: &[u8]) {
    out[at..at + bytes.len()].copy_from_slice(bytes);
}

fn build(o: &Options, elf: &Elf, base: u64, image: u64, manifest: &str, segments: &[Segment], relocs: &[u64]) -> Vec<u8> {
    let manifest_at = HEADER;
    let table_at = (manifest_at + manifest.len()).next_multiple_of(8);
    let relocs_at = table_at + segments.len() * SEGMENT;
    let mut data_at = relocs_at + relocs.len() * 8;
    let mut out = vec![0u8; data_at];
    out[..8].copy_from_slice(MAGIC);
    put(&mut out, 8, &VERSION.to_le_bytes());
    put(&mut out, 12, &(HEADER as u32).to_le_bytes());
    put(&mut out, 24, &(elf.entry - base).to_le_bytes());
    put(&mut out, 32, &image.to_le_bytes());
    put(&mut out, 40, &(o.stack as u32).to_le_bytes());
    for (at, value) in [(44, manifest_at), (48, manifest.len()), (52, table_at), (56, segments.len()), (60, relocs_at), (64, relocs.len())] {
        put(&mut out, at, &(value as u32).to_le_bytes());
    }
    let phdr = elf.phdr.wrapping_sub(base);
    put(&mut out, 68, &(elf.phnum as u32).to_le_bytes());
    put(&mut out, 72, &phdr.to_le_bytes());
    put(&mut out, manifest_at, manifest.as_bytes());
    for (i, s) in segments.iter().enumerate() {
        let row = table_at + i * SEGMENT;
        put(&mut out, row, &(data_at as u64).to_le_bytes());
        put(&mut out, row + 8, &(s.data.len() as u32).to_le_bytes());
        put(&mut out, row + 12, &s.flags.to_le_bytes());
        put(&mut out, row + 16, &s.at.to_le_bytes());
        put(&mut out, row + 24, &s.size.to_le_bytes());
        data_at += s.data.len();
    }
    for (i, r) in relocs.iter().enumerate() {
        put(&mut out, relocs_at + i * 8, &r.to_le_bytes());
    }
    for s in segments {
        out.extend_from_slice(&s.data);
    }
    let total = (out.len() + 64) as u64;
    put(&mut out, 16, &total.to_le_bytes());
    let hash = sha512::digest(&out);
    out.extend_from_slice(&hash);
    out
}

fn pack(o: &Options) -> Result<String, String> {
    if !good_name(&o.name) {
        return Err(format!("{} is not a package name (lowercase letters, digits and '-')", o.name));
    }
    if !good_version(&o.version) {
        return Err(format!("{}: version {} is not a version this kernel reads (1 to 4 parts, at most 9 digits each)", o.name, o.version));
    }
    let manifest = manifest(o)?;
    let data = std::fs::read(&o.input).map_err(|e| format!("cannot read it: {e}"))?;
    let elf = elf::parse(&data)?;
    if elf.machine != o.arch {
        // A package that holds a program for one machine cannot go to the
        // other: the x86_64 one names the machine with the arch key, and the
        // kernel reads a package without the key as aarch64, so an x86_64
        // program packed without the key would never install.
        return Err(format!("{}: it is a {} program, but this pack writes packages for {}; repack it with --arch {}", o.name, elf::machine_name(elf.machine), elf::machine_name(o.arch), elf::machine_name(elf.machine)));
    }
    let base = elf.loads.iter().map(|l| l.vaddr & !(PAGE - 1)).min().unwrap();
    let mut segments = segments(&elf, &data, base)?;
    let relocs = relocate(&elf, base, &mut segments)?;
    let image = check(&elf, base, &segments, &relocs, o.stack)?;
    let app = build(o, &elf, base, image, &manifest, &segments, &relocs);
    std::fs::write(&o.output, &app).map_err(|e| format!("cannot write {}: {e}", o.output))?;
    let linked = match &elf.interp {
        Some(i) => format!("linked dynamically by {i}"),
        None => format!("{} relocations", relocs.len()),
    };
    Ok(format!("{}: {} bytes, {} segments, {linked}, {} KiB image, {} KiB stack", o.output, app.len(), segments.len(), image >> 10, o.stack >> 10))
}

fn good_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && !n.starts_with('-') && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn good_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() <= 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn good_path(p: &str) -> bool {
    p.len() <= PATH_MAX
        && p.starts_with("usr/")
        && p.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && c.len() <= 255 && !c.chars().any(char::is_control))
}

fn walk(root: &std::path::Path, rel: &str, out: &mut Vec<(String, u32, Vec<u8>)>) -> Result<(), String> {
    let dir = root.join(rel);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("cannot list {}: {e}", dir.display()))?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
    names.sort();
    for name in names {
        let path = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let full = root.join(&path);
        let meta = std::fs::metadata(&full).map_err(|e| format!("{path}: {e}"))?;
        if meta.is_dir() {
            if std::fs::symlink_metadata(&full).map_err(|e| format!("{path}: {e}"))?.file_type().is_symlink() {
                return Err(format!("{path} is a link to a folder; copy the folder instead"));
            }
            walk(root, &path, out)?;
        } else if meta.is_file() {
            if !good_path(&path) {
                return Err(format!("{path}: every file must be under usr/, with plain names"));
            }
            use std::os::unix::fs::PermissionsExt;
            let mode = if meta.permissions().mode() & 0o111 != 0 { 0o755 } else { 0o644 };
            let data = std::fs::read(&full).map_err(|e| format!("{path}: {e}"))?;
            out.push((path, mode, data));
        } else {
            return Err(format!("{path} is not a file or a folder"));
        }
    }
    Ok(())
}

fn elf_machine(data: &[u8]) -> Option<u16> {
    let head = data.get(0..20)?;
    if &head[0..4] != b"\x7fELF" || head[4] != 2 || head[5] != 1 {
        return None;
    }
    let machine = u16::from_le_bytes([head[18], head[19]]);
    (machine == elf::EM_AARCH64 || machine == elf::EM_X86_64).then_some(machine)
}

/// The machine of a file in the app format: the arch key of its manifest, and aarch64 without one.
fn app_machine(data: &[u8]) -> Option<u16> {
    if data.len() < HEADER || data[..8] != MAGIC[..] {
        return None;
    }
    let number = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    let at = number(44);
    let text = String::from_utf8_lossy(data.get(at..at.checked_add(number(48))?)?);
    let x86 = text.lines().any(|l| l.split_once('=').is_some_and(|(k, v)| k.trim() == "arch" && v.trim() == "x86_64"));
    Some(if x86 { elf::EM_X86_64 } else { elf::EM_AARCH64 })
}

fn pack_files(o: &Options) -> Result<String, String> {
    if !good_name(&o.name) {
        return Err(format!("{} is not a package name (lowercase letters, digits and '-')", o.name));
    }
    if !good_version(&o.version) {
        return Err(format!("{}: version {} is not a version this kernel reads (1 to 4 parts, at most 9 digits each)", o.name, o.version));
    }
    if let Some(d) = o.depends.iter().find(|d| !good_name(d) || **d == o.name) {
        return Err(format!("--depends: '{d}' is not another package name"));
    }
    let mut files = Vec::new();
    walk(std::path::Path::new(&o.input), "", &mut files)?;
    if files.is_empty() || files.len() > FILES_MAX {
        return Err(format!("{} files; a package holds 1 to {FILES_MAX}", files.len()));
    }
    // A files package can hold programs, as ELF files or in the app format:
    // each must be for the machine the package is packed for, or the kernel
    // would refuse to start it.
    for (path, _, data) in &files {
        if let Some(m) = elf_machine(data).or_else(|| app_machine(data)) {
            if m != o.arch {
                return Err(format!("{path} is a {} program, but this package is packed for {}; repack it with --arch {}", elf::machine_name(m), elf::machine_name(o.arch), elf::machine_name(m)));
            }
        }
    }
    let mut manifest = format!("name = {}\nversion = {}\n", o.name, o.version);
    // The machine the package was packed for: aarch64 is what a package
    // packed before the key existed means, so it stays out of the manifest.
    if o.arch == elf::EM_X86_64 {
        manifest += "arch = x86_64\n";
    }
    manifest += "kind = files\n";
    if !o.depends.is_empty() {
        manifest += &format!("depends = {}\n", o.depends.join(", "));
    }
    let mut list = String::new();
    for (path, mode, data) in &files {
        list += &format!("{mode:o} {} {path}\n", data.len());
    }
    let list_at = (HEADER + manifest.len()).next_multiple_of(8);
    let data_at = (list_at + list.len()).next_multiple_of(8);
    let data_len: usize = files.iter().map(|f| f.2.len()).sum();
    let total = data_at + data_len + 64;
    if total as u64 > IMAGE_MAX {
        return Err(format!("the package would be {} KiB, more than {} KiB", total >> 10, IMAGE_MAX >> 10));
    }
    let mut out = vec![0u8; data_at];
    out[..8].copy_from_slice(MAGIC);
    put(&mut out, 8, &FILES_VERSION.to_le_bytes());
    put(&mut out, 12, &(HEADER as u32).to_le_bytes());
    put(&mut out, 16, &(total as u64).to_le_bytes());
    for (at, value) in [(44, HEADER), (48, manifest.len()), (52, list_at), (56, list.len()), (60, data_at), (64, data_len)] {
        put(&mut out, at, &(value as u32).to_le_bytes());
    }
    put(&mut out, HEADER, manifest.as_bytes());
    put(&mut out, list_at, list.as_bytes());
    for (_, _, data) in &files {
        out.extend_from_slice(data);
    }
    let hash = sha512::digest(&out);
    out.extend_from_slice(&hash);
    std::fs::write(&o.output, &out).map_err(|e| format!("cannot write {}: {e}", o.output))?;
    Ok(format!("{}: {} bytes, {} files", o.output, out.len(), files.len()))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = match options(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("pack: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let packed = match o.kind.as_deref() {
        None if !o.depends.is_empty() => Err(String::from("--depends is only for --kind files")),
        None => pack(&o),
        Some("files") => pack_files(&o),
        Some(k) => Err(format!("--kind must be files, not '{k}'")),
    };
    match packed {
        Ok(summary) => {
            println!("{summary}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("pack: {}: {e}", o.input);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{manifest, options, pack, pack_files, Options, elf::test_elf};

    fn packed(extra: &[&str]) -> Result<String, String> {
        let args: Vec<String> = ["a.elf", "b.app", "--name", "x", "--version", "1.0"]
            .into_iter()
            .chain(extra.iter().copied())
            .map(String::from)
            .collect();
        manifest(&options(&args)?)
    }

    fn has_line(text: &str, line: &str) -> bool {
        text.lines().any(|l| l == line)
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (plain, coded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(super::base64(plain.as_bytes()), coded);
        }
    }

    #[test]
    fn icon_is_embedded_and_checked() {
        let dir = std::env::temp_dir().join(format!("pack-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.png");
        std::fs::write(&good, b"\x89PNG\r\n\x1a\nrest").unwrap();
        let text = packed(&["--icon", good.to_str().unwrap()]).unwrap();
        assert!(has_line(&text, &format!("icon = {}", super::base64(b"\x89PNG\r\n\x1a\nrest"))));
        let bad = dir.join("bad.png");
        std::fs::write(&bad, b"GIF89a").unwrap();
        assert!(packed(&["--icon", bad.to_str().unwrap()]).is_err());
        let big = dir.join("big.png");
        let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
        data.resize(super::ICON_MAX + 1, 0);
        std::fs::write(&big, data).unwrap();
        assert!(packed(&["--icon", big.to_str().unwrap()]).is_err());
        assert!(packed(&["--icon", dir.join("missing.png").to_str().unwrap()]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opens_strips_leading_dots_and_lowercases() {
        let text = packed(&["--opens", ".PNG,jpg"]).unwrap();
        assert!(has_line(&text, "opens = png,jpg"));
    }

    #[test]
    fn opens_rejects_bad_extensions() {
        assert!(packed(&["--opens", "pn g"]).is_err());
        assert!(packed(&["--opens", "abcdefghijklmnop"]).is_err());
    }

    #[test]
    fn instances_accepts_one_and_many() {
        let one = packed(&["--instances", "one"]).unwrap();
        assert!(has_line(&one, "instances = one"));
        let many = packed(&["--instances", "many"]).unwrap();
        assert!(has_line(&many, "instances = many"));
    }

    #[test]
    fn instances_rejects_other_values() {
        assert!(packed(&["--instances", "two"]).is_err());
    }

    #[test]
    fn no_opens_or_instances_without_flags() {
        let text = packed(&[]).unwrap();
        assert!(!text.lines().any(|l| l.starts_with("opens")));
        assert!(!text.lines().any(|l| l.starts_with("instances")));
    }

    #[test]
    fn files_package_lists_every_file_under_usr() {
        let dir = std::env::temp_dir().join(format!("pack-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("usr/include/x")).unwrap();
        std::fs::write(dir.join("usr/include/x/a.h"), b"int a;\n").unwrap();
        std::fs::write(dir.join("usr/include/b.h"), b"").unwrap();
        let out = dir.with_extension("pkg");
        let args: Vec<String> = ["--kind", "files", dir.to_str().unwrap(), out.to_str().unwrap(), "--name", "x", "--version", "1.2", "--depends", "zlib"].into_iter().map(String::from).collect();
        super::pack_files(&options(&args).unwrap()).unwrap();
        let data = std::fs::read(&out).unwrap();
        assert_eq!(&data[..8], b"BRAMBLE\0");
        assert_eq!(u16::from_le_bytes([data[8], data[9]]), 2);
        let text = String::from_utf8_lossy(&data);
        assert!(text.contains("kind = files\ndepends = zlib\n"));
        assert!(text.contains("644 0 usr/include/b.h\n644 7 usr/include/x/a.h\n"));
        assert_eq!(&data[data.len() - 64..], &crate::sha512::digest(&data[..data.len() - 64]));
        std::fs::write(dir.join("stray.txt"), b"x").unwrap();
        assert!(super::pack_files(&options(&args).unwrap()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_file(&out).unwrap();
    }

    #[test]
    fn keeps_name_and_version() {
        let text = packed(&[]).unwrap();
        assert!(has_line(&text, "name = x"));
        assert!(has_line(&text, "version = 1.0"));
    }

    fn elf_file(dir: &std::path::Path, machine: u16) -> std::path::PathBuf {
        // No relocations: a relocation inside the one RX segment would be
        // refused by pack's segment check, and this test is about the machine.
        let path = dir.join(format!("elf-{machine}"));
        std::fs::write(&path, test_elf(machine, None)).unwrap();
        path
    }

    fn files_options(dir: &std::path::Path, out: &std::path::Path, extra: &[&str]) -> Result<Options, String> {
        let args: Vec<String> = ["--kind", "files", dir.to_str().unwrap(), out.to_str().unwrap(), "--name", "x", "--version", "1.2"]
            .into_iter()
            .chain(extra.iter().copied())
            .map(String::from)
            .collect();
        options(&args)
    }

    #[test]
    fn a_version_with_letters_is_rejected_and_named() {
        let args: Vec<String> = ["a.elf", "b.app", "--name", "tmux", "--version", "3.8a"].into_iter().map(String::from).collect();
        let e = pack(&options(&args).unwrap()).unwrap_err();
        assert!(e.contains("tmux") && e.contains("3.8a") && e.contains("not a version this kernel reads"), "got: {e}");
        let dir = std::env::temp_dir().join(format!("pack-ver-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("usr/share")).unwrap();
        std::fs::write(dir.join("usr/share/a.txt"), b"a\n").unwrap();
        let out = dir.with_extension("pkg");
        let e = pack_files(&files_options(&dir, &out, &["--version", "3.8a"]).unwrap()).unwrap_err();
        assert!(e.contains("x") && e.contains("3.8a") && e.contains("not a version this kernel reads"), "got: {e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_version_with_five_parts_or_long_parts_is_rejected() {
        for v in ["1.2.3.4.5", "1234567890", "1.1234567890"] {
            let args: Vec<String> = ["a.elf", "b.app", "--name", "x", "--version", v].into_iter().map(String::from).collect();
            let e = pack(&options(&args).unwrap()).unwrap_err();
            assert!(e.contains(v), "version {v} was not named: {e}");
        }
    }

    #[test]
    fn an_x86_64_elf_is_refused_for_aarch64_and_packed_only_with_the_key() {
        let dir = std::env::temp_dir().join(format!("pack-x86-elf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let elf = elf_file(&dir, super::elf::EM_X86_64);
        let out = dir.join("x.app");
        let base: Vec<String> = [elf.to_str().unwrap(), out.to_str().unwrap(), "--name", "x", "--version", "1.0", "--arch", "aarch64"].into_iter().map(String::from).collect();
        let e = pack(&options(&base).unwrap()).unwrap_err();
        assert!(e.contains("x86_64") && e.contains("aarch64") && e.contains("--arch"), "got: {e}");
        let with: Vec<String> = base.iter().cloned().chain(["--arch".to_string(), "x86_64".to_string()]).collect();
        pack(&options(&with).unwrap()).unwrap();
        let data = std::fs::read(&out).unwrap();
        let (m_at, m_len) = {
            let (a, b) = (u32::from_le_bytes(data[44..48].try_into().unwrap()), u32::from_le_bytes(data[48..52].try_into().unwrap()));
            (a as usize, b as usize)
        };
        let text = String::from_utf8_lossy(&data[m_at..m_at + m_len]);
        assert!(has_line(&text, "arch = x86_64"), "the x86_64 app does not name its machine: {text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_files_package_refuses_an_app_of_the_other_machine() {
        let dir = std::env::temp_dir().join(format!("pack-files-app-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("usr/bin")).unwrap();
        let (out, tool) = (dir.with_extension("pkg"), dir.join("usr/bin/tool"));
        for (arch, machine, other) in [("aarch64", super::elf::EM_AARCH64, "x86_64"), ("x86_64", super::elf::EM_X86_64, "aarch64")] {
            let elf = elf_file(&std::env::temp_dir(), machine);
            let args: Vec<String> = [elf.to_str().unwrap(), tool.to_str().unwrap(), "--name", "tool", "--version", "1.0", "--arch", arch].into_iter().map(String::from).collect();
            pack(&options(&args).unwrap()).unwrap();
            pack_files(&files_options(&dir, &out, &["--arch", arch]).unwrap()).unwrap();
            let e = pack_files(&files_options(&dir, &out, &["--arch", other]).unwrap()).unwrap_err();
            assert!(e.contains("usr/bin/tool") && e.contains(arch) && e.contains(other), "got: {e}");
        }
        std::fs::remove_file(&out).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_files_package_refuses_an_elf_of_the_other_machine() {
        let dir = std::env::temp_dir().join(format!("pack-files-elf-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("usr/bin")).unwrap();
        std::fs::create_dir_all(dir.join("usr/include")).unwrap();
        std::fs::write(dir.join("usr/include/a.h"), b"int a;\n").unwrap();
        let out = dir.with_extension("pkg");
        std::fs::write(dir.join("usr/bin/tool"), test_elf(super::elf::EM_X86_64, None)).unwrap();
        let e = pack_files(&files_options(&dir, &out, &[]).unwrap()).unwrap_err();
        assert!(e.contains("usr/bin/tool") && e.contains("x86_64") && e.contains("aarch64"), "got: {e}");
        let e = pack_files(&files_options(&dir, &out, &["--arch", "x86_64"]).unwrap()).unwrap();
        assert!(e.contains("2 files"), "got: {e}");
        std::fs::remove_file(&out).unwrap();
        std::fs::write(dir.join("usr/bin/tool"), test_elf(super::elf::EM_AARCH64, None)).unwrap();
        let e = pack_files(&files_options(&dir, &out, &["--arch", "x86_64"]).unwrap()).unwrap_err();
        assert!(e.contains("usr/bin/tool") && e.contains("aarch64") && e.contains("x86_64"), "got: {e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_files_package_with_only_data_files_is_untouched_by_the_elf_check() {
        let dir = std::env::temp_dir().join(format!("pack-files-data-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("usr/share")).unwrap();
        std::fs::write(dir.join("usr/share/plain.txt"), b"plain\n").unwrap();
        std::fs::write(dir.join("usr/share/blob.bin"), vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 3, 0]).unwrap();
        let out = dir.with_extension("pkg");
        pack_files(&files_options(&dir, &out, &[]).unwrap()).unwrap();
        std::fs::remove_file(&out).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_manifest_names_the_machine_only_when_it_is_not_aarch64() {
        // aarch64 is what a package packed before the key existed means, so it
        // stays out of the manifest; x86_64 names itself.
        let aarch = packed(&[]).unwrap();
        assert!(!aarch.lines().any(|l| l.starts_with("arch")));
        let x86 = packed(&["--arch", "x86_64"]).unwrap();
        assert!(has_line(&x86, "arch = x86_64"));
        let dir = std::env::temp_dir().join(format!("pack-files-arch-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("usr/include")).unwrap();
        std::fs::write(dir.join("usr/include/a.h"), b"int a;\n").unwrap();
        let plain = dir.with_extension("aarch64.pkg");
        let args: Vec<String> = ["--kind", "files", dir.to_str().unwrap(), plain.to_str().unwrap(), "--name", "x", "--version", "1.2"].into_iter().map(String::from).collect();
        super::pack_files(&options(&args).unwrap()).unwrap();
        let aarch_text = String::from_utf8_lossy(&std::fs::read(&plain).unwrap()).into_owned();
        assert!(!aarch_text.contains("arch = "));
        let marked = dir.with_extension("x86_64.pkg");
        let args: Vec<String> = ["--kind", "files", dir.to_str().unwrap(), marked.to_str().unwrap(), "--name", "x", "--version", "1.2", "--arch", "x86_64"].into_iter().map(String::from).collect();
        super::pack_files(&options(&args).unwrap()).unwrap();
        let x86_text = String::from_utf8_lossy(&std::fs::read(&marked).unwrap()).into_owned();
        assert!(x86_text.contains("arch = x86_64\nkind = files\n"));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_file(&plain).unwrap();
        std::fs::remove_file(&marked).unwrap();
    }
}
