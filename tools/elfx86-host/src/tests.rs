use alloc::vec;
use alloc::vec::Vec;

use crate::app::{self, Program, Reloc};

/// Where task.rs maps an image. Any page-aligned address above the file works
/// here; the point is that a pointer slot ends up at load address + addend.
const IMAGE_AT: u64 = 0x4_0000_0000;

const HELLO: &[u8] = include_bytes!("../data/hello-x86.bin");
const TABLE: &[u8] = include_bytes!("../data/table-x86.bin");
const ARM64: &[u8] = include_bytes!("../data/hello-arm64.bin");
const FILES: [&[u8]; 3] = [HELLO, TABLE, ARM64];

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const DT_NULL: u64 = 0;
const DT_RELA: u64 = 7;
const DT_RELASZ: u64 = 8;

/// The machine this build loads and the name it puts in its error.
/// `--no-default-features` asks the same loader what it would be on a Pi.
#[cfg(feature = "wyse")]
mod abi {
    pub const MACHINE: u16 = 62;
    pub const NAMES: &str = "x86_64";
    pub const LDSO_TAIL: &str = "ld-musl-x86_64.so.1";
    pub const REJECT: &str = "not built for x86_64";
    pub const OTHER: &str = "aarch64";
}

#[cfg(not(feature = "wyse"))]
mod abi {
    pub const MACHINE: u16 = 183;
    pub const NAMES: &str = "aarch64";
    pub const LDSO_TAIL: &str = "ld-musl-aarch64.so.1";
    pub const REJECT: &str = "not built for arm64";
    pub const OTHER: &str = "x86_64";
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

fn machine_of(file: &[u8]) -> u16 {
    u16_at(file, 18)
}

/// R_*_RELATIVE of the file's own architecture, so the file checks below hold
/// whichever view of src/app.rs this build compiled.
fn relative_of(file: &[u8]) -> u32 {
    match machine_of(file) {
        62 => 8,
        183 => 1027,
        m => panic!("{}: machine {m} is neither arm64 nor x86_64", name(file)),
    }
}

fn mine() -> impl Iterator<Item = &'static [u8]> {
    FILES.into_iter().filter(|f| machine_of(f) == abi::MACHINE)
}

struct Row {
    kind: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
}

/// (the load rows, the DT_RELA address and size) straight from the file, the
/// way any ELF reader would: this test must not trust the code it checks.
fn rows_and_rela(file: &[u8]) -> (Vec<Row>, (u64, u64)) {
    let (phoff, phnum) = (u64_at(file, 32) as usize, u16_at(file, 56) as usize);
    let rows: Vec<Row> = (0..phnum)
        .map(|i| {
            let h = phoff + i * 56;
            Row { kind: u32_at(file, h), offset: u64_at(file, h + 8), vaddr: u64_at(file, h + 16), filesz: u64_at(file, h + 32) }
        })
        .collect();
    let dynamic = rows.iter().find(|r| r.kind == PT_DYNAMIC).expect("a dynamic section");
    let mut rela = (0u64, 0u64);
    for e in file[dynamic.offset as usize..(dynamic.offset + dynamic.filesz) as usize].as_chunks::<16>().0 {
        match (u64_at(e, 0), u64_at(e, 8)) {
            (DT_NULL, _) => break,
            (DT_RELA, v) => rela.0 = v,
            (DT_RELASZ, v) => rela.1 = v,
            _ => {}
        }
    }
    (rows, rela)
}

/// The (r_offset, r_info type, r_addend) triples of .rela.dyn, read from the file.
fn entries(file: &[u8]) -> Vec<(u64, u32, u64)> {
    let (rows, (rela, size)) = rows_and_rela(file);
    let row = rows.iter().find(|r| r.kind == PT_LOAD && r.vaddr <= rela && rela + size <= r.vaddr + r.filesz).expect("the relocation table is loaded");
    let at = (row.offset + rela - row.vaddr) as usize;
    file[at..at + size as usize].as_chunks::<24>().0.iter().map(|r| (u64_at(r, 0), u32_at(r, 8), u64_at(r, 16))).collect()
}

fn base_of(file: &[u8]) -> u64 {
    rows_and_rela(file).0.iter().filter(|r| r.kind == PT_LOAD).map(|r| r.vaddr).min().unwrap() & !0xfff
}

/// The image as task.rs's `fill` builds it: segments in, relocations applied.
fn fill(app: &app::App, file: &Program) -> Vec<u8> {
    let flat = file.flat().unwrap();
    let mut image = vec![0u8; app.image_size as usize];
    for s in &app.segments {
        image[s.at as usize..s.at as usize + s.file.len()].copy_from_slice(&flat[s.file.clone()]);
    }
    for r in app.relocs() {
        let at = r.at() as usize;
        let value = match r {
            Reloc::Add(_) => u64_at(&image, at).wrapping_add(IMAGE_AT),
            Reloc::Set(_, addend) => addend.wrapping_add(IMAGE_AT),
        };
        image[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    image
}

/// (slot, value) pairs as src/app.rs reports them.
fn relocs(app: &app::App) -> Vec<(u64, u64)> {
    app.relocs().map(|r| match r {
        Reloc::Set(at, addend) => (at, addend),
        Reloc::Add(at) => (at, u64::MAX),
    }).collect()
}

#[test]
fn programs_of_this_builds_architecture_are_accepted() {
    assert!(mine().next().is_some(), "no test program is built for {}", abi::NAMES);
    for file in mine() {
        let prog = Program::whole(file.to_vec());
        let app = app::open(&prog, 0).unwrap_or_else(|why| panic!("{}: {why}", name(file)));
        assert!(!app.segments.is_empty(), "{}: no segments", name(file));
        assert!(app.interp.is_none(), "{}: a static program should name no linker", name(file));
        let exec = app.segments.iter().any(|s| s.flags & app::EXECUTE != 0 && s.at <= app.entry && app.entry < s.at + s.size);
        assert!(exec, "{}: entry {:x} is not in an execute segment", name(file), app.entry);
    }
}

#[test]
fn the_other_architecture_is_rejected_by_name() {
    for file in FILES {
        let prog = Program::whole(file.to_vec());
        let found = app::open(&prog, 0).map(|_| ());
        if machine_of(file) == abi::MACHINE {
            assert!(found.is_ok(), "{}: rejected a program of this build's own architecture", name(file));
            continue;
        }
        let why = found.err().unwrap_or_else(|| panic!("{}: accepted a program of the other architecture", name(file)));
        assert!(why.starts_with("cannot run this ELF program: "), "{why}");
        assert!(why.contains(abi::REJECT), "{why} does not say what this kernel loads");
        assert!(!why.contains(abi::OTHER), "{why} names {}, which this kernel does not load", abi::OTHER);
    }
}

#[test]
fn only_relative_relocations_are_used() {
    // The counts are what `llvm-readelf -W -r` reports for the same files.
    for (file, want) in [(HELLO, 7u32), (TABLE, 10), (ARM64, 17)] {
        let (none, relative) = entries(file).into_iter().fold((0u32, 0u32), |mut n, (_, info, _)| {
            match info {
                0 => n.0 += 1,
                t if t == relative_of(file) => n.1 += 1,
                t => panic!("{}: relocation type {t}", name(file)),
            }
            n
        });
        assert_eq!(none, 0, "{}: R_*_NONE entries", name(file));
        assert_eq!(relative, want, "{}: RELATIVE relocations, readelf says {want}", name(file));
    }
}

#[test]
fn every_relative_slot_ends_up_at_base_plus_addend() {
    for file in mine() {
        let prog = Program::whole(file.to_vec());
        let app = app::open(&prog, 0).unwrap_or_else(|why| panic!("{}: {why}", name(file)));
        let base = base_of(file);
        let image = fill(&app, &prog);
        let from_file = entries(file);
        let from_loader = relocs(&app);
        assert_eq!(from_loader.len(), from_file.len(), "{}: the loader counted {} relocations, the file has {}", name(file), from_loader.len(), from_file.len());
        for ((offset, info, addend), (at, value)) in from_file.iter().zip(&from_loader) {
            assert_eq!(*info, relative_of(file), "{}: type", name(file));
            assert_eq!(*offset - base, *at, "{}: r_offset {:x} is not the slot the loader writes", name(file), offset);
            assert_eq!(*addend - base, *value, "{}: r_addend {:x} is not the value the loader keeps", name(file), addend);
            let want = IMAGE_AT + *value;
            let slot = *at as usize;
            assert_eq!(u64_at(&image, slot), want, "{}: slot {:x} does not hold base + addend", name(file), offset);
            assert!(want >= IMAGE_AT && want < IMAGE_AT + app.image_size, "{}: slot {:x} points at {:x}, outside the image", name(file), offset, want);
        }
    }
}

#[test]
fn the_musl_linker_path_follows_the_target() {
    assert!(app::LDSO.ends_with(abi::LDSO_TAIL), "{} is not the {} musl linker", app::LDSO, abi::NAMES);
    assert!(app::LDSO.starts_with("/lib/"), "{} is not in /lib", app::LDSO);
    assert!(rows_and_rela(HELLO).0.iter().all(|r| r.kind != PT_INTERP), "a static-pie program names no linker");
    // What open_program does when the path is the musl linker: parse it as a
    // linker image, which a static-pie file with no PT_INTERP is.
    let own = mine().next().unwrap();
    assert!(app::open_program(&Program::whole(own.to_vec()), 0, app::LDSO).is_ok(), "{}: refused as a linker image", name(own));
}

fn name(file: &[u8]) -> &'static str {
    if file == HELLO {
        "hello-x86.bin"
    } else if file == TABLE {
        "table-x86.bin"
    } else if file == ARM64 {
        "hello-arm64.bin"
    } else {
        "a program"
    }
}

/// Follow-up 1: the Intel auxv promises ring-3 FSGSBASE, because the kernel
/// sets CR4.FSGSBASE on every core in arch/x86_64/entry.rs before it enables
/// interrupts, and glibc's TLS and the user runtime use rdfsbase/wrfsbase.
/// The value lives in src/app.rs, where the loader that hands it over lives;
/// the Pi build has no such bit to promise and the arm64 auxv is unchanged, so
/// this test exists only in the view that has the constant.
#[test]
#[cfg(feature = "wyse")]
fn the_intel_auxv_says_fsgsbase_is_usable_in_ring_3() {
    assert_eq!(app::AUXV_HWCAP2, 1 << 1, "bit 1 is HWCAP2_FSGSBASE");
    assert_eq!(app::AUXV_HWCAP2.count_ones(), 1, "nothing else is promised: AVX512, WAITPKG and the rest of the word are Gemini Lake's missing features");
}

/// Follow-up 2: glibc's x86_64 loader is /lib64/ld-linux-x86-64.so.2, so the
/// Intel build's system library list has to hold /lib64 or every glibc program
/// on the 5070 is refused before it starts. The Pi list stays at two
/// directories, and a traversal is refused in both views.
#[test]
fn the_system_library_list_holds_the_intel_loader_directory() {
    let ls = "/usr/compat/debian/bin/ls";
    let loader = "/lib64/ld-linux-x86-64.so.2";
    assert_eq!(app::library_allowed(loader, ls), cfg!(feature = "wyse"), "{loader} is a system library only where the loader lives there");
    for path in ["/lib/libc.so.6", "/usr/lib/libc.so.6", "/usr/compat/debian/usr/lib/libc.so.6"] {
        assert!(app::library_allowed(path, ls), "{path} was never allowed and must stay allowed");
    }
    // The extra directory does not make a traversal into it work.
    assert!(!app::library_allowed("/lib64/../../etc/shadow", ls), "a .. component is refused");
    assert!(!app::library_allowed("/etc/shadow", ls), "and /lib64 did not widen what is outside");
    // A neighbour of the program is still allowed on its own footing.
    assert!(app::library_allowed("/usr/compat/debian/bin/libfoo.so", ls));
}

const PT_GNU_RELRO: u32 = 0x6474e552;
const PT_TLS: u32 = 7;

/// The Stage 3 programs' PT_TLS shape: zig static-pie puts the TLS block in
/// the hole between two LOAD segments, and with only a .tbss the segment has
/// p_filesz = 0, p_memsz = sizeof(int) (the __errno of musl's errno module).
/// musl's __init_tls re-homes the block beside its own TCB and reads
/// base + p_vaddr only when p_filesz is nonzero, so a loader that ignores
/// PT_TLS loads these correctly. The slot is rewritten into the shape; the
/// GNU_RELRO one is picked because the loader already ignores it, so the
/// mutation changes nothing the loader looks at. A program whose TLS carries
/// initialised bytes (p_filesz > 0) in such a hole is the shape this loader
/// does not yet map - Linux maps the segment's file and bss for static
/// programs - and no Stage 3 program is of that shape.
#[test]
fn a_tls_block_in_the_hole_between_loads_is_accepted() {
    let file = mine().next().expect("no program of this build's architecture");
    let mut data = file.to_vec();
    let (phoff, phnum) = (u64_at(&data, 32) as usize, u16_at(&data, 56) as usize);
    let loads: Vec<(u64, u64)> = (0..phnum)
        .filter_map(|i| {
            let h = phoff + i * 56;
            (u32_at(&data, h) == PT_LOAD).then(|| (u64_at(&data, h + 16), u64_at(&data, h + 16) + u64_at(&data, h + 40)))
        })
        .collect();
    // The middle of the first gap between consecutive LOAD ranges is where a
    // TLS origin sits in the corpus; any address in the gap is one.
    let gap = loads.iter().zip(loads.iter().skip(1)).find_map(|((_, loe), (hi, _))| (*loe < *hi).then(|| (*loe + 1, *hi))).expect("zig static-pie leaves a gap between loads");
    let slot = (0..phnum).find(|i| u32_at(&data, phoff + i * 56) == PT_GNU_RELRO).expect("the test program is zig static-pie and carries a GNU_RELRO slot");
    let h = phoff + slot * 56;
    data[h..h + 4].copy_from_slice(&PT_TLS.to_le_bytes());
    let v = (gap.0 + gap.1) / 2;
    data[h + 16..h + 16 + 8].copy_from_slice(&(v - (v % 4)).to_le_bytes());
    data[h + 32..h + 32 + 8].copy_from_slice(&0u64.to_le_bytes());
    data[h + 40..h + 40 + 8].copy_from_slice(&4u64.to_le_bytes());
    data[h + 48..h + 48 + 8].copy_from_slice(&4u64.to_le_bytes());
    let prog = Program::whole(data);
    let app = app::open(&prog, 0).unwrap_or_else(|why| panic!("{}: refused a program whose only new segment is a hole TLS block: {why}", name(file)));
    assert!(app.interp.is_none(), "the shape is still a static program");
}

/// Follow-up 3: x86 has no alignment requirement on an entry point - a jump
/// lands where it lands - so an Intel program starting at an odd byte is a
/// whole program. The arm64 check stays, because there the branch cannot.
#[test]
fn an_entry_point_has_to_be_in_code_but_only_the_intel_build_asks_nothing_more() {
    let file = mine().next().expect("no program of this build's architecture");
    let mut data = file.to_vec();
    let entry = u64_at(&data, 24);
    // One byte into the instruction, which is where a hand-linked or oddly
    // compiled x86 program can really start.
    data[24..32].copy_from_slice(&(entry + 1).to_le_bytes());
    let found = app::open(&Program::whole(data), 0).map(|app| app.entry);
    if cfg!(feature = "wyse") {
        assert_eq!(found, Ok(entry + 1), "the Intel build refused an entry for being unaligned");
    } else {
        let why = found.err().expect("the arm64 build accepted an entry that cannot be branched to");
        assert!(why.contains("execute segment"), "{why} does not say what it refused");
    }
    // Unaligned and outside every segment is refused in both views: dropping
    // the alignment rule leaves the segment rule in place.
    let mut far = file.to_vec();
    let out = app::open(&Program::whole(far.clone()), 0).map(|app| app.image_size + 0x1000).unwrap();
    far[24..32].copy_from_slice(&(out + 1).to_le_bytes());
    assert!(app::open(&Program::whole(far), 0).is_err(), "an entry past the image is refused unaligned and aligned alike");
}

// ---------------------------------------------------------------------------
// A packed BRAMBLE app names the machine its instructions are for with the
// manifest's `arch` key; a key-less manifest was packed before the key
// existed and means aarch64. The refusal lives in app::build, which is the
// one place every path that starts a program comes through: the shell's load
// and run, a package's program, a login item and the desktop launch. The ELF
// refusal above is the same rule for plain ELF files, which name their
// machine in the header instead.

/// The machine the host manifest key spells: `arch = x86_64` or `arch = aarch64`.
fn packed_arch_key() -> &'static str {
    if cfg!(feature = "wyse") { "x86_64" } else { "aarch64" }
}

/// The machine the other view's key spells.
fn packed_other_arch_key() -> &'static str {
    if cfg!(feature = "wyse") { "aarch64" } else { "x86_64" }
}

/// A minimal packed app in memory: one read-only execute segment, no
/// relocations, no program headers of its own, and the manifest given. The
/// point is the shape the loader accepts, so the arch check is all that varies.
fn packed_app(manifest: &str) -> Vec<u8> {
    let manifest = manifest.as_bytes();
    let seg_data_at = 96 + 32; // after the one segment-table row
    let manifest_at = seg_data_at + 8; // after the segment's eight bytes of code
    let body_len = manifest_at + manifest.len();
    let mut file = vec![0u8; body_len + 64]; // the hash follows the body
    file[..8].copy_from_slice(b"BRAMBLE\0");
    file[8..10].copy_from_slice(&1u16.to_le_bytes()); // format version
    file[12..16].copy_from_slice(&96u32.to_le_bytes()); // header size
    let size = file.len() as u64;
    file[16..24].copy_from_slice(&size.to_le_bytes()); // size
    file[24..32].copy_from_slice(&0x1000u64.to_le_bytes()); // entry, in the code segment
    file[32..40].copy_from_slice(&0x2000u64.to_le_bytes()); // image size, two pages
    file[40..44].copy_from_slice(&0x1_0000u32.to_le_bytes()); // stack, 64 KiB
    file[44..48].copy_from_slice(&(manifest_at as u32).to_le_bytes());
    file[48..52].copy_from_slice(&(manifest.len() as u32).to_le_bytes());
    file[52..56].copy_from_slice(&96u32.to_le_bytes()); // segment table
    file[56..60].copy_from_slice(&1u32.to_le_bytes()); // one segment
    file[60..64].copy_from_slice(&(manifest_at as u32).to_le_bytes()); // empty relocation table
    file[64..68].copy_from_slice(&0u32.to_le_bytes());
    file[68..72].copy_from_slice(&1u32.to_le_bytes()); // one program header
    file[72..80].copy_from_slice(&0u64.to_le_bytes()); // its address, outside every segment
    file[seg_data_at..seg_data_at + 8].copy_from_slice(b"\x94\x00\x00\x51\xc0\x03\x5f\xd6"); // ret
    // The one segment row: file offset, size, flags, load address, size.
    file[96..104].copy_from_slice(&(seg_data_at as u64).to_le_bytes());
    file[104..108].copy_from_slice(&8u32.to_le_bytes());
    file[108..112].copy_from_slice(&5u32.to_le_bytes()); // read + execute
    file[112..120].copy_from_slice(&0x1000u64.to_le_bytes());
    file[120..128].copy_from_slice(&0x1000u64.to_le_bytes());
    file[manifest_at..body_len].copy_from_slice(manifest);
    let sum = crate::sha512::digest(&file[..body_len]);
    file[body_len..].copy_from_slice(&sum);
    file
}

#[test]
fn a_packed_app_of_this_builds_architecture_is_accepted() {
    // The key naming this build's machine, and no key at all when this build
    // is the one a key-less package was packed for: both load.
    let own = format!("name = packed\nversion = 1.0\narch = {}\n", packed_arch_key());
    let prog = Program::whole(packed_app(&own));
    let app = app::open(&prog, 0).unwrap_or_else(|why| panic!("a packed app of this architecture was refused: {why}"));
    assert!(app.segments.iter().any(|s| s.flags & app::EXECUTE != 0 && s.at <= app.entry && app.entry < s.at + s.size));
    if !cfg!(feature = "wyse") {
        let bare = "name = packed\nversion = 1.0\n";
        assert!(app::open(&Program::whole(packed_app(bare)), 0).is_ok(), "a key-less manifest means aarch64, which this build loads");
    }
}

#[test]
fn a_packed_app_of_the_other_architecture_is_refused_by_name() {
    let other = format!("name = packed\nversion = 1.0\narch = {}\n", packed_other_arch_key());
    let why = app::open(&Program::whole(packed_app(&other)), 0).err().expect("a packed app of the other architecture was accepted");
    assert!(why.starts_with("cannot run this program: "), "{why}");
    assert!(why.contains(packed_other_arch_key()), "{why} does not name the machine the app is packed for");
    assert!(why.contains(abi::NAMES), "{why} does not say what this kernel loads");
    // A key-less manifest is the other machine's on this build: refused the
    // same way, because gdb.app and strace.app of an old build carry no key.
    if cfg!(feature = "wyse") {
        let bare = "name = packed\nversion = 1.0\n";
        let why = app::open(&Program::whole(packed_app(bare)), 0).err().expect("a key-less packed app was accepted on Intel, where it means an aarch64 package");
        assert!(why.starts_with("cannot run this program: "), "{why}");
        assert!(why.contains("aarch64"), "{why} does not say what the app is packed for");
    }
}
