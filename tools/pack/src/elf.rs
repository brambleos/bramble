pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

pub const EM_AARCH64: u16 = 183;
pub const EM_X86_64: u16 = 62;

pub fn machine_name(m: u16) -> &'static str {
    match m {
        EM_AARCH64 => "aarch64",
        EM_X86_64 => "x86_64",
        _ => "another",
    }
}
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_PHDR: u32 = 6;
const PT_INTERP: u32 = 3;
const PT_TLS: u32 = 7;
const PHDR_SIZE: u64 = 56;
const DYN_SIZE: u64 = 16;
const RELA_SIZE: u64 = 24;

const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_PLTRELSZ: u64 = 2;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;
const DT_RELAENT: u64 = 9;
const DT_REL: u64 = 17;
const DT_RELSZ: u64 = 18;
const DT_JMPREL: u64 = 23;
const DT_TEXTREL: u64 = 22;
const DT_FLAGS: u64 = 30;
const DT_RELRSZ: u64 = 35;
const DT_RELR: u64 = 36;
const DF_TEXTREL: u64 = 4;
const TEXTREL: &str = "it has text relocations, which would make its code writable; rebuild it with -fPIC";

const R_AARCH64_RELATIVE: u64 = 1027;
const R_X86_64_RELATIVE: u64 = 8;

#[derive(Debug)]
pub struct Load {
    pub vaddr: u64,
    pub offset: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
}

#[derive(Debug)]
pub struct Reloc {
    pub place: u64,
    pub addend: u64,
}

#[derive(Debug)]
pub struct Elf {
    pub machine: u16,
    pub entry: u64,
    pub phdr: u64,
    pub phnum: u16,
    pub loads: Vec<Load>,
    pub relocs: Vec<Reloc>,
    pub interp: Option<String>,
}

fn bytes(data: &[u8], at: u64, len: u64) -> Result<&[u8], String> {
    let end = at.checked_add(len).ok_or("an offset overflows")?;
    let (at, end) = (usize::try_from(at).map_err(|_| "an offset is too big")?, usize::try_from(end).map_err(|_| "an offset is too big")?);
    data.get(at..end).ok_or_else(|| "it is cut short (a header points past the end of the file)".to_string())
}

fn u16_at(data: &[u8], at: u64) -> Result<u16, String> {
    Ok(u16::from_le_bytes(bytes(data, at, 2)?.try_into().unwrap()))
}

fn u32_at(data: &[u8], at: u64) -> Result<u32, String> {
    Ok(u32::from_le_bytes(bytes(data, at, 4)?.try_into().unwrap()))
}

fn u64_at(data: &[u8], at: u64) -> Result<u64, String> {
    Ok(u64::from_le_bytes(bytes(data, at, 8)?.try_into().unwrap()))
}

fn check_header(data: &[u8]) -> Result<(), String> {
    if bytes(data, 0, 4)? != b"\x7fELF" {
        return Err("it is not an ELF file".into());
    }
    if bytes(data, 4, 2)? != [2, 1] {
        return Err("it is not a 64-bit little-endian ELF file".into());
    }
    let machine = u16_at(data, 18)?;
    if machine != EM_AARCH64 && machine != EM_X86_64 {
        return Err(format!("it is not an aarch64 or x86_64 program (machine {machine})"));
    }
    match u16_at(data, 16)? {
        ET_DYN => Ok(()),
        ET_EXEC => Err("it is not position-independent (ET_EXEC); link a static PIE with -pie".into()),
        other => Err(format!("it is not an executable (ELF type {other})")),
    }
}

pub fn parse(data: &[u8]) -> Result<Elf, String> {
    check_header(data)?;
    let entry = u64_at(data, 24)?;
    let phoff = u64_at(data, 32)?;
    let phentsize = u16_at(data, 54)? as u64;
    let phnum = u16_at(data, 56)?;
    if phentsize < PHDR_SIZE || phnum == 0 {
        return Err(format!("its program headers are {phentsize} bytes, expected {PHDR_SIZE}"));
    }
    let mut loads = Vec::new();
    let mut dynamic = None;
    let mut phdr = None;
    let mut interp = None;
    for i in 0..phnum as u64 {
        let at = phoff.checked_add(i * phentsize).ok_or("a program header offset overflows")?;
        let kind = u32_at(data, at)?;
        let load = Load {
            flags: u32_at(data, at + 4)?,
            offset: u64_at(data, at + 8)?,
            vaddr: u64_at(data, at + 16)?,
            filesz: u64_at(data, at + 32)?,
            memsz: u64_at(data, at + 40)?,
        };
        match kind {
            PT_LOAD => loads.push(load),
            PT_PHDR => phdr = Some(load),
            PT_DYNAMIC => dynamic = Some(load),
            PT_INTERP => interp = Some(load),
            PT_TLS => {}
            _ => {}
        }
    }
    if loads.is_empty() {
        return Err("it has no PT_LOAD segments".into());
    }
    for (i, l) in loads.iter().enumerate() {
        if l.memsz < l.filesz {
            return Err(format!("PT_LOAD {i} is bigger in the file than in memory"));
        }
        bytes(data, l.offset, l.filesz)?;
    }
    let interp = match interp {
        Some(i) => {
            let name = bytes(data, i.offset, i.filesz)?;
            let name = std::str::from_utf8(name.strip_suffix(&[0]).unwrap_or(name)).map_err(|_| "the name of its dynamic linker is not text")?;
            if phdr.is_none() {
                return Err("it names a dynamic linker but has no PT_PHDR".into());
            }
            Some(name.to_string())
        }
        None => None,
    };
    let machine = u16_at(data, 18)?;
    let x86 = machine == EM_X86_64;
    let relocs = match dynamic {
        Some(d) if interp.is_some() => {
            text_relocations(data, &d)?;
            Vec::new()
        }
        Some(d) => relocations(data, &loads, &d, x86)?,
        None => Vec::new(),
    };
    let phdr = match phdr {
        Some(p) => p.vaddr,
        None => match loads.iter().find(|l| l.offset <= phoff && phoff < l.offset + l.filesz) {
            Some(l) => l.vaddr + (phoff - l.offset),
            None => return Err("its program headers are not mapped by any PT_LOAD".into()),
        },
    };
    Ok(Elf { machine, entry, phdr, phnum, loads, relocs, interp })
}

fn text_relocations(data: &[u8], dynamic: &Load) -> Result<(), String> {
    for i in 0..dynamic.filesz / DYN_SIZE {
        let at = dynamic.offset + i * DYN_SIZE;
        match (u64_at(data, at)?, u64_at(data, at + 8)?) {
            (DT_NULL, _) => break,
            (DT_TEXTREL, _) => return Err(TEXTREL.into()),
            (DT_FLAGS, flags) if flags & DF_TEXTREL != 0 => return Err(TEXTREL.into()),
            _ => {}
        }
    }
    Ok(())
}

fn file_offset(loads: &[Load], vaddr: u64, len: u64) -> Result<u64, String> {
    let end = vaddr.checked_add(len).ok_or("a dynamic table address overflows")?;
    loads
        .iter()
        .find(|l| l.vaddr <= vaddr && end <= l.vaddr.saturating_add(l.filesz))
        .map(|l| l.offset + (vaddr - l.vaddr))
        .ok_or_else(|| format!("the relocation table at {vaddr:#x} is not in the file"))
}

fn relocations(data: &[u8], loads: &[Load], dynamic: &Load, x86: bool) -> Result<Vec<Reloc>, String> {
    let (mut rela, mut relasz, mut relaent) = (0, 0, RELA_SIZE);
    for i in 0..dynamic.filesz / DYN_SIZE {
        let at = dynamic.offset + i * DYN_SIZE;
        let (tag, value) = (u64_at(data, at)?, u64_at(data, at + 8)?);
        match tag {
            DT_NULL => break,
            DT_NEEDED => return Err("it needs a shared library (DT_NEEDED)".into()),
            DT_REL | DT_RELSZ if value != 0 => return Err("it has REL relocations; only RELA is supported".into()),
            DT_RELR | DT_RELRSZ if value != 0 => {
                return Err("it has packed RELR relocations; link without -z pack-relative-relocs".into());
            }
            DT_JMPREL | DT_PLTRELSZ if value != 0 => return Err("it has PLT relocations; link a static PIE".into()),
            DT_RELA => rela = value,
            DT_RELASZ => relasz = value,
            DT_RELAENT => relaent = value,
            _ => {}
        }
    }
    if relasz == 0 {
        return Ok(Vec::new());
    }
    if relaent != RELA_SIZE || relasz % RELA_SIZE != 0 {
        return Err(format!("its relocation entries are {relaent} bytes, expected {RELA_SIZE}"));
    }
    let table = file_offset(loads, rela, relasz)?;
    (0..relasz / RELA_SIZE).map(|i| reloc(data, table + i * RELA_SIZE, i, x86)).collect()
}

fn reloc(data: &[u8], at: u64, index: u64, x86: bool) -> Result<Reloc, String> {
    let (place, info, addend) = (u64_at(data, at)?, u64_at(data, at + 8)?, u64_at(data, at + 16)?);
    let kind = info & 0xffff_ffff;
    if kind != if x86 { R_X86_64_RELATIVE } else { R_AARCH64_RELATIVE } || info >> 32 != 0 {
        return Err(format!(
            "relocation {index} at {place:#x} is {}; only the relative relocation is allowed",
            reloc_name(kind)
        ));
    }
    Ok(Reloc { place, addend })
}

fn reloc_name(kind: u64) -> String {
    match kind {
        257 => "R_AARCH64_ABS64".into(),
        1024 => "R_AARCH64_COPY".into(),
        1025 => "R_AARCH64_GLOB_DAT".into(),
        1026 => "R_AARCH64_JUMP_SLOT".into(),
        1027 => "R_AARCH64_RELATIVE with a symbol".into(),
        1030 => "R_AARCH64_TLS_TPREL64".into(),
        1031 => "R_AARCH64_TLSDESC".into(),
        1032 => "R_AARCH64_IRELATIVE".into(),
        8 => "R_X86_64_RELATIVE with a symbol".into(),
        other => format!("relocation type {other}"),
    }
}

/// A minimal 64-bit little-endian ELF: one RX PT_LOAD over the whole file
/// plus a PT_DYNAMIC holding a single entry, with or without one
/// relocation. Test fixture only: it is not a program, it is a shape.
#[cfg(test)]
pub(crate) fn test_elf(machine: u16, reloc: Option<u64>) -> Vec<u8> {
    fn put_u16(d: &mut [u8], at: usize, v: u16) {
        d[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u32(d: &mut [u8], at: usize, v: u32) {
        d[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u64(d: &mut [u8], at: usize, v: u64) {
        d[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    {
        const CODE: usize = 176;
        const DYN: usize = 192;
        const RELA: usize = 256;
        let total = if reloc.is_some() { RELA + 24 } else { DYN + 64 };
        let mut d = vec![0u8; total];
        d[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
        d[4] = 2;
        d[5] = 1;
        d[6] = 1;
        put_u16(&mut d, 16, 3); // ET_DYN
        put_u16(&mut d, 18, machine);
        put_u32(&mut d, 20, 1);
        put_u64(&mut d, 24, 0x1000);
        put_u64(&mut d, 32, 64);
        put_u16(&mut d, 52, 64);
        put_u16(&mut d, 54, 56);
        put_u16(&mut d, 56, 2);
        // The RX segment covers the whole file so the dynamic and rela
        // tables are in it.
        put_u32(&mut d, 64, 1);
        put_u32(&mut d, 68, 5);
        put_u64(&mut d, 72, 0);
        put_u64(&mut d, 80, 0x1000);
        put_u64(&mut d, 88, 0x1000);
        put_u64(&mut d, 96, total as u64);
        put_u64(&mut d, 104, total as u64);
        put_u64(&mut d, 112, 0x1000);
        // PT_DYNAMIC over the dynamic table only.
        put_u32(&mut d, 120, 2);
        put_u32(&mut d, 124, 3);
        put_u64(&mut d, 128, DYN as u64);
        put_u64(&mut d, 136, (0x1000 + DYN) as u64);
        put_u64(&mut d, 144, (0x1000 + DYN) as u64);
        put_u64(&mut d, 152, 64);
        put_u64(&mut d, 160, 64);
        put_u64(&mut d, 168, 0x1000);
        // The dynamic table: DT_RELA, DT_RELASZ, DT_RELAENT, DT_NULL.
        put_u64(&mut d, DYN, 7);
        put_u64(&mut d, DYN + 8, (0x1000 + RELA) as u64);
        put_u64(&mut d, DYN + 16, 8);
        put_u64(&mut d, DYN + 24, if reloc.is_some() { 24 } else { 0 });
        put_u64(&mut d, DYN + 32, 9);
        put_u64(&mut d, DYN + 40, 24);
        if let Some(kind) = reloc {
            // (r_offset, r_info, r_addend)
            put_u64(&mut d, RELA, 0x1000);
            put_u64(&mut d, RELA + 8, kind);
            put_u64(&mut d, RELA + 16, 0x2000);
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::{machine_name, parse, test_elf, EM_AARCH64, EM_X86_64};

    const R_AARCH64_RELATIVE: u64 = 1027;
    const R_X86_64_RELATIVE: u64 = 8;

    #[test]
    fn accepts_an_aarch64_static_pie_with_relative_relocs() {
        let elf = parse(&test_elf(EM_AARCH64, Some(R_AARCH64_RELATIVE))).expect("aarch64 parses");
        assert_eq!(elf.machine, EM_AARCH64);
        assert_eq!(elf.relocs.len(), 1);
        assert_eq!(elf.relocs[0].place, 0x1000);
        assert_eq!(elf.relocs[0].addend, 0x2000);
    }

    #[test]
    fn accepts_an_x86_64_static_pie_with_relative_relocs() {
        let elf = parse(&test_elf(EM_X86_64, Some(R_X86_64_RELATIVE))).expect("x86_64 parses");
        assert_eq!(elf.machine, EM_X86_64);
        assert_eq!(elf.relocs.len(), 1);
        assert_eq!(elf.relocs[0].addend, 0x2000);
    }

    #[test]
    fn rejects_an_aarch64_elf_with_x86_64_relocs() {
        let error = parse(&test_elf(EM_AARCH64, Some(R_X86_64_RELATIVE))).unwrap_err();
        assert!(error.contains("only the relative relocation"), "{error}");
    }

    #[test]
    fn rejects_an_x86_64_elf_with_aarch64_relocs() {
        let error = parse(&test_elf(EM_X86_64, Some(R_AARCH64_RELATIVE))).unwrap_err();
        assert!(error.contains("only the relative relocation"), "{error}");
    }

    #[test]
    fn rejects_another_machine() {
        let error = parse(&test_elf(3, None)).unwrap_err(); // i386
        assert!(error.contains("not an aarch64 or x86_64"), "{error}");
    }

    #[test]
    fn machine_names_match() {
        assert_eq!(machine_name(EM_AARCH64), "aarch64");
        assert_eq!(machine_name(EM_X86_64), "x86_64");
        assert_eq!(machine_name(3), "another");
    }
}
