use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(target_arch = "aarch64")]
use crate::cpu::sysreg;
use crate::vfs;

pub const ROOT: &str = "/usr/compat/debian";
#[cfg(not(feature = "wyse"))]
pub const LOADER: &str = "/lib/ld-linux-aarch64.so.1";
#[cfg(feature = "wyse")]
pub const LOADER: &str = "/lib64/ld-linux-x86-64.so.2";
#[cfg(not(feature = "wyse"))]
pub const PLATFORM: &str = "aarch64";
#[cfg(feature = "wyse")]
pub const PLATFORM: &str = "x86_64";
pub const LIBRARIES: [&str; 2] = ["/usr/compat/debian/lib/", "/usr/compat/debian/usr/lib/"];
// rt_sigreturn's instruction sequence for the compat loader: aarch64 is
// mov x8, #139; svc 0. x86_64 is mov rax, 15; syscall, then int3 padding so
// the tail of the page can never run off the end.
#[cfg(target_arch = "aarch64")]
pub const TRAMPOLINE: [u32; 2] = [0xd280_1168, 0xd400_0001];
#[cfg(target_arch = "x86_64")]
pub const TRAMPOLINE: [u32; 3] = [0x0fc7_4848, 0x0f00_0000, 0xcc05];
#[cfg(not(feature = "wyse"))]
const SONAME: &[u8] = b"ld-linux-aarch64.so.1";
#[cfg(feature = "wyse")]
const SONAME: &[u8] = b"ld-linux-x86-64.so.2";
const PASS: [&str; 2] = ["/proc", "/dev"];
const LINKS: &str = "/usr/compat/debian/usr/share/bramble-compat";
const MADE: &str = "/usr/compat/debian/var/lib/bramble-compat";
const MADE_FILE: &str = "links";
const PT_DYNAMIC: u32 = 2;
const PT_NOTE: u32 = 4;
const PT_LOAD: u32 = 1;
const DT_NULL: u64 = 0;
const DT_STRTAB: u64 = 5;
const DT_SONAME: u64 = 14;
const NT_GNU_ABI_TAG: u32 = 1;

pub fn loader(name: &str) -> Option<String> {
    (name == LOADER).then(|| format!("{ROOT}{name}"))
}

pub fn is_loader(real: &str) -> bool {
    real.starts_with(ROOT) && vfs::with(|fs| fs.resolve(vfs::ROOT, &format!("{ROOT}{LOADER}")).ok().map(|id| fs.path(id) == real)).flatten().unwrap_or(false)
}

pub fn permissions(path: &str, given: u32) -> u32 {
    if path.starts_with(ROOT) && path.as_bytes().get(ROOT.len()) == Some(&b'/') { given | crate::app::PERM_NETWORK | crate::app::PERM_JIT } else { given }
}

pub fn missing_loader(name: &str) -> Option<String> {
    (name == LOADER).then(|| format!("it is a glibc program and needs {name}; install the debian-base package, which puts Debian's C library in {ROOT}"))
}

pub fn brand(file: &crate::app::Program, interp: Option<&str>) -> bool {
    if interp.is_some_and(|i| i.starts_with(ROOT)) {
        return true;
    }
    let Some(headers) = program_headers(file) else { return false };
    let mut dynamic = None;
    for (kind, offset, size) in headers.iter().copied() {
        if kind == PT_NOTE && abi_tag(file.get(offset..offset.saturating_add(size)).unwrap_or(&[])) {
            return true;
        }
        if kind == PT_DYNAMIC {
            dynamic = file.get(offset..offset.saturating_add(size));
        }
    }
    interp.is_none() && dynamic.is_some_and(|d| file.flat().is_some_and(|f| soname(f, d)))
}

/// The ELF machine word. On x86-64 every ELF program the kernel runs is a
/// Linux binary: there is no other x86-64 syscall convention to brand, and
/// the static musl images that answer first have no interpreter, no ABI
/// note, and no dynamic section for `brand` to read. Native-status on the
/// Pi is decided by the same field where the Pi's own programs carry it.
pub fn machine_x86(file: &crate::app::Program) -> bool {
    // The Bramble container puts its own header where the ELF header of a
    // bare file would be, so the embedded image is found by its magic in
    // the first page rather than assumed at offset zero. A container or
    // bare ELF both answer the same way from here.
    let Some(f) = file.flat() else { return false };
    let head = &f[..f.len().min(4096)];
    match head.windows(4).position(|w| w == b"\x7fELF") {
        Some(at) => u16_at(head, at + 18) == Some(62),
        None => false,
    }
}

fn program_headers(file: &crate::app::Program) -> Option<Vec<(u32, usize, usize)>> {
    let head = file.get(0..64)?;
    if !head.starts_with(b"\x7fELF") || head[4] != 2 || head[5] != 1 {
        return None;
    }
    let (phoff, phentsize, phnum) = (u64_at(head, 32)? as usize, u16_at(head, 54)? as usize, u16_at(head, 56)? as usize);
    if phentsize != 56 || phnum > 64 {
        return None;
    }
    let table = file.get(phoff..phoff.checked_add(phnum * 56)?)?;
    let mut out = Vec::new();
    for i in 0..phnum {
        let h = i * 56;
        out.push((u32_at(table, h)?, u64_at(table, h + 8)? as usize, u64_at(table, h + 32)? as usize));
    }
    Some(out)
}

fn abi_tag(notes: &[u8]) -> bool {
    let mut at = 0;
    while at + 12 <= notes.len() {
        let (namesz, descsz, kind) = (u32_at(notes, at).unwrap_or(0) as usize, u32_at(notes, at + 4).unwrap_or(0) as usize, u32_at(notes, at + 8).unwrap_or(0));
        let name = notes.get(at + 12..at + 12 + namesz).unwrap_or(&[]);
        if kind == NT_GNU_ABI_TAG && name == b"GNU\0" && descsz >= 4 && u32_at(notes, at + 12 + namesz.next_multiple_of(4)) == Some(0) {
            return true;
        }
        at += 12 + namesz.next_multiple_of(4) + descsz.next_multiple_of(4);
    }
    false
}

fn soname(file: &[u8], dynamic: &[u8]) -> bool {
    let (mut strtab, mut name) = (None, None);
    for e in dynamic.as_chunks::<16>().0 {
        match (u64_at(e, 0), u64_at(e, 8)) {
            (Some(DT_NULL), _) => break,
            (Some(DT_STRTAB), Some(v)) => strtab = Some(v),
            (Some(DT_SONAME), Some(v)) => name = Some(v),
            _ => {}
        }
    }
    let (Some(strtab), Some(name)) = (strtab, name) else { return false };
    let Some(at) = to_file(file, strtab.saturating_add(name)) else { return false };
    file.get(at..at + SONAME.len() + 1).is_some_and(|s| &s[..SONAME.len()] == SONAME && s[SONAME.len()] == 0)
}

fn to_file(file: &[u8], vaddr: u64) -> Option<usize> {
    let (phoff, phnum) = (u64_at(file, 32)? as usize, u16_at(file, 56)? as usize);
    (0..phnum).find_map(|i| {
        let h = phoff + i * 56;
        let (kind, offset, va, filesz) = (u32_at(file, h)?, u64_at(file, h + 8)?, u64_at(file, h + 16)?, u64_at(file, h + 32)?);
        (kind == PT_LOAD && va <= vaddr && vaddr < va.saturating_add(filesz)).then(|| (offset + vaddr - va) as usize)
    })
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn u64_at(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(d.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

pub fn hwcap() -> (u64, u64) {
    // The ARM feature registers below drive the aarch64 HWCAP pair; on
    // x86_64 the same pair comes from the CPUID leaves the cpu layer reads.
    #[cfg(target_arch = "aarch64")]
    {
        let pfr0 = sysreg!(id_aa64pfr0_el1);
    let isar0 = sysreg!(id_aa64isar0_el1);
    let isar1 = sysreg!(id_aa64isar1_el1);
    let field = |v: u64, at: u64| (v >> at) & 0xF;
    let (fp, simd) = (field(pfr0, 16), field(pfr0, 20));
    let mut cap = 0u64;
    let mut cap2 = 0u64;
    let mut set = |on: bool, bit: u32| {
        if on {
            cap |= 1 << bit;
        }
    };
    set(fp != 0xF, 0);
    set(simd != 0xF, 1);
    set(field(isar0, 4) >= 1, 3);
    set(field(isar0, 4) >= 2, 4);
    set(field(isar0, 8) >= 1, 5);
    set(field(isar0, 12) >= 1, 6);
    set(field(isar0, 16) >= 1, 7);
    set(field(isar0, 20) >= 2, 8);
    set(fp == 1, 9);
    set(simd == 1, 10);
    set(field(isar0, 28) >= 1, 12);
    set(field(isar1, 12) >= 1, 13);
    set(field(isar1, 16) >= 1, 14);
    set(field(isar1, 20) >= 1, 15);
    set(field(isar1, 0) >= 1, 16);
    set(field(isar0, 32) >= 1, 17);
    set(field(isar0, 36) >= 1, 18);
    set(field(isar0, 40) >= 1, 19);
    set(field(isar0, 44) >= 1, 20);
    set(field(isar0, 12) >= 2, 21);
    set(field(isar0, 48) >= 1, 23);
    set(field(isar1, 20) >= 2, 26);
    set(field(isar0, 52) >= 1, 27);
    if field(isar1, 0) >= 2 {
        cap2 |= 1;
    }
    if field(isar0, 52) >= 2 {
        cap2 |= 1 << 7;
    }
    if field(isar1, 32) >= 1 {
        cap2 |= 1 << 8;
    }
        (cap, cap2)
    }
    #[cfg(target_arch = "x86_64")]
    crate::cpu::hwcap()
}

pub fn redirect(path: String) -> String {
    if !path.starts_with('/') || path == ROOT || path.starts_with(ROOT) && path.as_bytes().get(ROOT.len()) == Some(&b'/') {
        return path;
    }
    let mut parts: Vec<&str> = Vec::new();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return path;
    }
    let norm = format!("/{}", parts.join("/"));
    if PASS.iter().any(|p| norm == *p || norm.starts_with(p) && norm.as_bytes()[p.len()] == b'/') {
        return path;
    }
    let alt = format!("{ROOT}{norm}{}", if path.ends_with('/') { "/" } else { "" });
    let parent = format!("{ROOT}/{}", parts[..parts.len() - 1].join("/"));
    let pick = vfs::with(|fs| {
        if fs.resolve_link(vfs::ROOT, &alt).is_ok() {
            return true;
        }
        if fs.resolve_link(vfs::ROOT, &norm).is_ok() {
            return false;
        }
        fs.resolve(vfs::ROOT, &parent).ok().and_then(|id| fs.node(id)).is_some_and(|n| n.is_dir()) && fs.resolve(vfs::ROOT, ROOT).is_ok()
    });
    if pick == Some(true) { alt } else { path }
}

fn plain(path: &str) -> bool {
    !path.is_empty() && path.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.chars().any(char::is_control))
}

fn inside(link: &str, target: &str) -> bool {
    if target.is_empty() || target.starts_with('/') || target.chars().any(char::is_control) {
        return false;
    }
    let mut depth = link.matches('/').count() as i64;
    for p in target.split('/') {
        match p {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

fn wanted(fs: &vfs::Vfs) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(dir) = fs.resolve(vfs::ROOT, LINKS) else { return out };
    for id in fs.children(dir).unwrap_or_default() {
        if !fs.node(id).is_some_and(|n| n.name.ends_with(".links") && !n.is_dir()) {
            continue;
        }
        let Ok(data) = fs.read(id) else { continue };
        for line in String::from_utf8_lossy(&data).lines() {
            if let Some((link, target)) = line.split_once('\t')
                && plain(link)
                && inside(link, target)
            {
                out.push((String::from(link), String::from(target)));
            }
        }
    }
    out
}

pub fn settle(fs: &vfs::Vfs) {
    if fs.resolve(vfs::ROOT, ROOT).is_err() {
        return;
    }
    let want = wanted(fs);
    let keep: BTreeSet<&str> = want.iter().map(|(l, _)| l.as_str()).collect();
    let record = format!("{MADE}/{MADE_FILE}");
    let before = fs.resolve(vfs::ROOT, &record).and_then(|id| fs.read(id)).map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_default();
    for old in before.lines().filter(|l| plain(l) && !keep.contains(l)) {
        if let Ok(id) = fs.resolve_link(vfs::ROOT, &format!("{ROOT}/{old}"))
            && fs.is_link(id)
        {
            let _ = fs.remove(id, false);
        }
    }
    let mut made = String::new();
    for (link, target) in &want {
        let full = format!("{ROOT}/{link}");
        let (dir, name) = full.rsplit_once('/').unwrap_or((ROOT, link));
        let present = fs.resolve_link(vfs::ROOT, &full).ok();
        if present.is_some_and(|id| !fs.is_link(id) || fs.readlink(id).is_ok_and(|t| t == *target)) {
            if present.is_some_and(|id| fs.is_link(id)) {
                made.push_str(link);
                made.push('\n');
            }
            continue;
        }
        if let Some(id) = present {
            let _ = fs.remove(id, false);
        }
        if let Ok(parent) = fs.mkdir_all(dir, 0, 0)
            && fs.symlink(parent, name, target, 0, 0).is_ok()
        {
            made.push_str(link);
            made.push('\n');
        }
    }
    if made != before
        && let Ok(dir) = fs.mkdir_all(MADE, 0, 0)
    {
        let id = fs.lookup(dir, MADE_FILE).or_else(|_| fs.create(dir, MADE_FILE, false, 0, 0));
        if let Ok(id) = id {
            let _ = fs.write(id, made.as_bytes(), false);
        }
    }
}
