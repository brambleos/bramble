use super::memmap::{self, MemoryMap, Range};
use super::msr;
use super::paging::{self, Bad, Backend, Cache, Error, Flush, KernelMap, KernelWindow, Map, Mapper, Prot, Size, ENTRIES};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// A stand-in for physical memory: frame n lives at address n * 4096 inside one
// aligned buffer, and the free list hands frames out from the top down.

struct Mem {
    buf: Vec<u64>,
    free: Vec<u64>,
}

impl Mem {
    fn new(frames: usize) -> Self {
        Mem {
            buf: vec![0u64; frames * ENTRIES],
            free: (1..frames as u64).rev().map(|f| f * paging::PAGE).collect(),
        }
    }

    fn left(&self) -> usize {
        self.free.len()
    }

    fn used(&self, of: usize) -> usize {
        of - self.free.len()
    }
}

impl Backend for Mem {
    fn take(&mut self) -> Option<u64> {
        self.free.pop()
    }

    fn give(&mut self, frame: u64) {
        self.free.push(frame);
    }

    fn page(&self, frame: u64) -> *mut u64 {
        let at = frame as usize / paging::PAGE as usize * ENTRIES;
        self.buf.as_ptr().wrapping_add(at) as *mut u64
    }
}

fn mapper(be: &mut Mem, gigabyte: bool) -> Mapper<'_, Mem> {
    let root = be.take().expect("a frame for the root table");
    let mut m = Mapper::new(be, root, gigabyte);
    m.zero_table(root);
    m
}

fn mapped(m: &Mapper<'_, Mem>) -> Vec<Map> {
    let mut v = Vec::new();
    m.walk(&mut |x| v.push(*x));
    v
}

// The UEFI memory map.

const STRIDE: usize = 48;

fn desc(kind: u32, phys: u64, pages: u64, attr: u64) -> [u8; STRIDE] {
    let mut b = [0xA5; STRIDE];
    b[0..4].copy_from_slice(&kind.to_le_bytes());
    b[8..16].copy_from_slice(&phys.to_le_bytes());
    b[16..24].copy_from_slice(&0u64.to_le_bytes());
    b[24..32].copy_from_slice(&pages.to_le_bytes());
    b[32..40].copy_from_slice(&attr.to_le_bytes());
    b
}

/// A Wyse 5070 with 4 GiB: firmware debris low down, the loader's own
/// allocations sitting in the middle of free memory, tables and runtime
/// services above 4 GiB, device windows at their standard places.
fn uefi_map() -> Vec<u8> {
    let mut b = Vec::new();
    for d in [
        desc(memmap::T_RESERVED, 0x0000_0000, 0x00100, 0),
        desc(memmap::T_BS_CODE, 0x0009_F000, 0x00008, memmap::A_WB),
        desc(memmap::T_BS_DATA, 0x0010_0000, 0x00100, memmap::A_WB),
        desc(memmap::T_CONVENTIONAL, 0x0020_0000, 0x09A00, memmap::A_WB),
        desc(memmap::T_KERNEL, 0x0100_0000, 0x00400, memmap::A_WB | memmap::A_XP),
        desc(memmap::T_BOOTINFO, 0x09B0_0000, 0x00010, memmap::A_WB),
        desc(memmap::T_CONVENTIONAL, 0x09C0_0000, 0xF6400, memmap::A_WB),
        desc(memmap::T_INITRD, 0x0A00_0000, 0x00100, memmap::A_WB),
        desc(memmap::T_ACPI_RECLAIM, 0x1_0000_0000, 0x00040, memmap::A_WB),
        desc(memmap::T_ACPI_NVS, 0x1_0004_0000, 0x00010, memmap::A_WB),
        desc(memmap::T_RT_CODE, 0x1_0005_0000, 0x00010, memmap::A_WB),
        desc(memmap::T_RT_DATA, 0x1_0006_0000, 0x00040, memmap::A_WB | memmap::A_RUNTIME),
        desc(memmap::T_PMEM, 0x1_0010_0000, 0x00100, memmap::A_NV),
        desc(memmap::T_CONVENTIONAL, 0x1_001A_0000, 0x00100, memmap::A_WB),
        desc(memmap::T_UNUSABLE, 0x1_0030_0000, 0x00100, 0),
        desc(memmap::T_MMIO_PORT, 0xE000_0000, 0x01000, memmap::A_UC),
        desc(memmap::T_MMIO, 0xFEC0_0000, 0x00001, memmap::A_UC),
        desc(memmap::T_MMIO, 0xFED0_0000, 0x00001, memmap::A_UC),
    ] {
        b.extend_from_slice(&d);
    }
    b
}

fn free_list(m: &MemoryMap) -> Vec<(u64, u64)> {
    m.free.iter().map(|r| (r.start, r.end)).collect()
}

static FREE: [(u64, u64); 5] = [
    (0x0010_0000, 0x0100_0000),
    (0x0140_0000, 0x09B0_0000),
    (0x09B1_0000, 0x0A00_0000),
    (0x0A10_0000, 0x1_0000_0000),
    (0x1_001A_0000, 0x1_002A_0000),
];

#[test]
fn uefi_memory_map_free_ranges() {
    let _p = Pge::locked();
    let m = MemoryMap::parse(&uefi_map(), STRIDE);
    // Boot services data and the conventional memory next to it merge into one
    // run, the first megabyte goes, and the kernel image, the BootInfo block and
    // the initrd are cut out of the middle of what is left.
    assert_eq!(free_list(&m), FREE.to_vec());
    assert_eq!(m.total_usable, 4091 * 0x10_0000 - 0x1_0000);
    assert_eq!(m.free.largest(), 0x1_0000_0000 - 0x0A10_0000);
    assert_eq!(m.ram_top, 0x1_002A_0000, "unusable and persistent memory are not RAM");
    assert!(!m.truncated);
    assert_eq!(m.acpi.iter().collect::<Vec<Range>>(), vec![Range { start: 0x1_0000_0000, end: 0x1_0004_0000 }]);
    assert_eq!(
        m.mmio.iter().collect::<Vec<Range>>(),
        vec![
            Range { start: 0xE000_0000, end: 0xE100_0000 },
            Range { start: 0xFEC0_0000, end: 0xFEC0_1000 },
            Range { start: 0xFED0_0000, end: 0xFED0_1000 },
        ]
    );
    let mut pairs = [(0u64, 0u64); 8];
    assert_eq!(m.ram_ranges(&mut pairs), 5);
    assert_eq!(&pairs[..5], &FREE);
}

#[test]
fn memory_map_honours_the_descriptor_stride() {
    let _p = Pge::locked();
    let wide = uefi_map();
    let tight: Vec<u8> = wide.chunks(STRIDE).flat_map(|d| d[..memmap::DESC_SIZE].to_vec()).collect();
    assert_eq!(free_list(&MemoryMap::parse(&tight, memmap::DESC_SIZE)), free_list(&MemoryMap::parse(&wide, STRIDE)));
    // A stride too small for the descriptor, and a map that is not a whole
    // number of descriptors, are both refused.
    assert_eq!(MemoryMap::parse(&wide, 32).free.len(), 0);
    assert_eq!(MemoryMap::parse(&wide[..wide.len() - 8], STRIDE).free.len(), 0);
    assert_eq!(MemoryMap::parse(&[], STRIDE).free.len(), 0);
    assert_eq!(MemoryMap::parse(&[0u8; 40], memmap::DESC_SIZE).total_usable, 0);
}

#[test]
fn memory_map_excludes_on_request() {
    let _p = Pge::locked();
    let mut m = MemoryMap::parse(&uefi_map(), STRIDE);
    // The loader left its stack as conventional memory; it sits in the second run.
    m.exclude(0x0900_0000, 0x0910_0000);
    assert_eq!(
        free_list(&m),
        vec![
            (0x0010_0000, 0x0100_0000),
            (0x0140_0000, 0x0900_0000),
            (0x0910_0000, 0x09B0_0000),
            (0x09B1_0000, 0x0A00_0000),
            (0x0A10_0000, 0x1_0000_0000),
            (0x1_001A_0000, 0x1_002A_0000),
        ]
    );
    assert_eq!(m.total_usable, 4091 * 0x10_0000 - 0x1_0000 - 0x10_0000);
    m.exclude(0x0010_0000, 0x1_002A_0000);
    assert!(m.free.is_empty());
    assert_eq!(m.total_usable, 0);
}

#[test]
fn ranges_merge_as_they_go_in() {
    let _p = Pge::locked();
    let mut r = memmap::Ranges::new();
    r.add(0x4000, 0x5000);
    r.add(0x1000, 0x2000);
    r.add(0x2000, 0x3000); // touches the last one
    r.add(0x2800, 0x2C00); // inside the merged one
    r.add(0x5000, 0x6000); // touches the first one
    r.add(0x3000, 0x3000); // empty
    assert_eq!(r.iter().collect::<Vec<Range>>(), vec![
        Range { start: 0x1000, end: 0x3000 },
        Range { start: 0x4000, end: 0x6000 },
    ]);
    assert_eq!(r.total(), 0x4000);
    assert_eq!(r.largest(), 0x2000);
    // Excluding the middle of one leaves the two halves, and excluding a whole
    // one (more than one) removes them.
    r.exclude(0x1800, 0x1C00);
    assert_eq!(r.get(1), Some(Range { start: 0x1C00, end: 0x3000 }));
    r.exclude(0x2000, 0x6000);
    assert_eq!(
        r.iter().collect::<Vec<Range>>(),
        vec![Range { start: 0x1000, end: 0x1800 }, Range { start: 0x1C00, end: 0x2000 }]
    );
    r.exclude(0, 0x1400);
    assert_eq!(r.get(0), Some(Range { start: 0x1400, end: 0x1800 }), "only the head went");
}

#[test]
fn types_sort_into_uses() {
    let _p = Pge::locked();
    assert_eq!(memmap::use_of(memmap::T_CONVENTIONAL), memmap::Use::Free);
    assert_eq!(memmap::use_of(memmap::T_BS_DATA), memmap::Use::Free);
    assert_eq!(memmap::use_of(memmap::T_LOADER_CODE), memmap::Use::Free);
    assert_eq!(memmap::use_of(memmap::T_ACPI_RECLAIM), memmap::Use::Acpi);
    assert_eq!(memmap::use_of(memmap::T_ACPI_NVS), memmap::Use::Nvs);
    assert_eq!(memmap::use_of(memmap::T_RT_DATA), memmap::Use::Runtime);
    assert_eq!(memmap::use_of(memmap::T_MMIO), memmap::Use::Mmio);
    assert_eq!(memmap::use_of(memmap::T_PMEM), memmap::Use::Persistent);
    assert_eq!(memmap::use_of(memmap::T_UNUSABLE), memmap::Use::Unusable);
    assert_eq!(memmap::use_of(memmap::T_BOOTINFO), memmap::Use::Loader);
    assert_eq!(memmap::use_of(0x8000_0004), memmap::Use::Unknown);
    assert_eq!(memmap::use_of(0xFFFF_FFFF), memmap::Use::Unknown);
    assert!(memmap::is_ram(memmap::T_ACPI_NVS) && memmap::is_ram(memmap::T_RESERVED));
    assert!(!memmap::is_ram(memmap::T_MMIO) && !memmap::is_ram(memmap::T_UNUSABLE));
}

// Page tables.

#[test]
fn map_and_unmap_4k() {
    let _p = Pge::set(false);
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    let frames = m.backend().left();
    assert_eq!(m.translate(0x1234_5000), None);
    m.map_4k(0x1234_5000, 0x0BAD_0000, Prot::DATA).unwrap();
    let t = m.translate(0x1234_5678).unwrap();
    assert_eq!((t.virt, t.frame, t.size), (0x1234_5000, 0x0BAD_0000, Size::K4));
    assert_eq!(t.phys(0x1234_5678), 0x0BAD_0678);
    assert!(t.writable() && !t.exec() && !t.user() && !t.global());
    assert_eq!(t.cache(), Cache::WriteBack);
    assert_eq!(m.backend().used(frames), 3, "a PDPT, a page directory and a page table");
    assert_eq!(m.map_4k(0x1234_5000, 0x0C0D_0000, Prot::DATA), Err(Error::Mapped), "nothing is overwritten by accident");
    assert_eq!(m.map_4k(0x1234_5000, 0x0BAD_0F00, Prot::DATA), Err(Error::Misaligned));
    m.unmap(0x1234_5000, 0x1000).unwrap();
    m.map_4k(0x1234_5000, 0x0BAD_0000, Prot::TEXT.user().global()).unwrap();
    let t = m.translate(0x1234_5FFF).unwrap();
    assert!(t.exec() && !t.writable() && t.user());
    // D35: the global bit is a request, and the core ignores the answer while
    // CR4.PGE is clear, so the entry must not claim it. Nothing in this tree
    // sets PGE; entry_with is the same entry with the gate pushed open.
    assert!(!t.global(), "no global bit while CR4.PGE is clear");
    assert!(Prot::TEXT.user().global().entry_with(Size::K4, true) & paging::GLOBAL != 0);
    assert_eq!(m.unmap(0x1234_5000, 1), Ok(()));
    assert_eq!(m.translate(0x1234_5000), None);
    assert_eq!(m.backend().left(), frames, "the tables came back");
    assert_eq!(m.unmap(0x1234_5000, 0x1000), Ok(()), "already gone is nothing to do");
}

#[test]
fn map_and_unmap_2m() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    let frames = m.backend().left();
    m.map_2m(0x4000_0000, 0x8000_0000, Prot::RAM).unwrap();
    let t = m.translate(0x4012_3456).unwrap();
    assert_eq!((t.virt, t.frame, t.size), (0x4000_0000, 0x8000_0000, Size::M2));
    assert_eq!(t.phys(0x4012_3456), 0x8012_3456);
    assert_eq!(t.entry & paging::LARGE, paging::LARGE);
    assert_eq!(m.backend().used(frames), 2, "a PDPT and a page directory");
    m.unmap(0x4000_0000, 1).unwrap();
    assert_eq!(m.translate(0x4000_0000), None, "the whole 2 MiB page went");
    assert_eq!(m.backend().left(), frames);
    assert_eq!(m.map_2m(0x4000_1000, 0x8000_0000, Prot::RAM), Err(Error::Misaligned));
    assert_eq!(m.map_2m(0x4000_0000, 0x8000_1000, Prot::RAM), Err(Error::Misaligned));
}

#[test]
fn map_and_unmap_1g() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    {
        let mut without = mapper(&mut be, false);
        assert_eq!(without.map_1g(0x4000_0000, 0x4000_0000, Prot::RAM), Err(Error::NotSupported));
    }
    let mut m = mapper(&mut be, true);
    let frames = m.backend().left();
    m.map_1g(0x4000_0000, 0x4000_0000, Prot::RAM).unwrap();
    let t = m.translate(0x4123_4578).unwrap();
    assert_eq!((t.virt, t.frame, t.size), (0x4000_0000, 0x4000_0000, Size::G1));
    assert_eq!(t.phys(0x4123_4578), 0x4123_4578);
    assert_eq!(t.entry & paging::LARGE, paging::LARGE);
    assert_eq!(m.backend().used(frames), 1, "only a page directory pointer table");
    assert_eq!(m.translate(0x1_0000_0000), None, "nothing else is mapped");
    m.unmap(0x4000_0000, 1).unwrap();
    assert_eq!(m.translate(0x4000_0000), None);
    assert_eq!(m.backend().left(), frames);
    assert_eq!(m.map_1g(0x4000_0000, 0x4000_0000, Prot::RAM), Ok(()));
    assert_eq!(m.unmap(0x4000_0000, 0x3FFF_FFFF), Ok(()) , "one entry covered it all");
    assert_eq!(m.translate(0x7FFF_FFFF), None);
}

#[test]
fn range_uses_the_largest_pages() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, true);
    // One gibibyte plus two mebibytes, aligned at both ends.
    m.map_range(0x4000_0000, 0x4000_0000, 0x4020_0000, Prot::RAM).unwrap();
    assert_eq!(sizes(&m), vec![(0x4000_0000, Size::G1), (0x8000_0000, Size::M2)]);

    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    m.map_range(0x4000_0000, 0x4000_0000, 0x40_0000, Prot::RAM).unwrap();
    assert_eq!(sizes(&m), vec![(0x4000_0000, Size::M2), (0x4020_0000, Size::M2)], "no 1 GiB pages when the CPU lacks them");

    // Out of alignment at the start, so 4 KiB pages until the 2 MiB boundary.
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, true);
    m.map_range(0x4000_1000, 0x4000_1000, 0x3F_F000, Prot::RAM).unwrap();
    let s = sizes(&m);
    assert_eq!(s.len(), 512, "one 2 MiB page and a page for every 4 KiB below it");
    assert_eq!(s[0], (0x4000_1000, Size::K4));
    assert_eq!(s[510], (0x401F_F000, Size::K4));
    assert_eq!(s[511], (0x4020_0000, Size::M2));

    // A range capped at 2 MiB never uses a 1 GiB page.
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, true);
    m.map_range_max(0x4000_0000, 0xC000_0000, 0x4000_0000, Prot::RAM, Size::M2).unwrap();
    let s = sizes(&m);
    assert_eq!(s.len(), 512);
    assert!(s.iter().all(|x| x.1 == Size::M2));
    assert_eq!(m.translate(0x7FFF_F000).unwrap().phys(0x7FFF_F000), 0xFFFF_F000, "the last page of the range");

    assert_eq!(m.map_range(0x4000_1800, 0x4000_1000, 0x1000, Prot::RAM), Err(Error::Misaligned));
    assert_eq!(m.map_range(paging::MAX_VA - 0x1000, 0, 0x2000, Prot::RAM), Err(Error::OutOfRange));
    assert_eq!(m.map_range(0x4000_0000, 0x4000_0000, 0, Prot::RAM), Ok(()));
}

fn sizes(m: &Mapper<'_, Mem>) -> Vec<(u64, Size)> {
    mapped(m).iter().map(|x| (x.virt, x.size)).collect()
}

#[test]
fn split_a_2m_page_keeps_the_other_511() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, true);
    let frames = m.backend().left();
    m.map_2m(0x4000_0000, 0x1000_0000, Prot::DATA).unwrap();
    let parent = m.translate(0x4000_0000).unwrap();
    assert_eq!(parent.size, Size::M2);

    // A narrower mapping inside it splits the page rather than losing it.
    m.map_4k(0x4000_0000, 0x2000_0000, Prot::RODATA).unwrap();
    assert_eq!(m.backend().used(frames), 3, "the parents and the table the split needed");

    for k in 1..ENTRIES as u64 {
        let t = m.translate(0x4000_0000 + k * 0x1000).unwrap();
        assert_eq!(t.size, Size::K4);
        assert_eq!(t.virt, 0x4000_0000 + k * 0x1000);
        assert_eq!(t.frame, 0x1000_0000 + k * 0x1000, "page {k} moved");
        assert_eq!(t.cache(), parent.cache());
        assert_eq!(t.writable(), parent.writable());
        assert_eq!(t.exec(), parent.exec());
        assert_eq!(t.user(), parent.user());
    }
    let first = m.translate(0x4000_0FFF).unwrap();
    assert_eq!((first.frame, first.writable(), first.exec()), (0x2000_0000, false, false));
    assert_eq!(m.translate(0x4020_0000), None, "only the one 2 MiB page was split");
}

#[test]
fn split_a_1g_page_to_4k() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, true);
    m.map_1g(0, 0x8000_0000, Prot::RAM).unwrap();
    m.split(0, Size::M2).unwrap();
    assert_eq!(m.translate(0x1234_5678).unwrap().size, Size::M2);
    m.split(0x1234_5678, Size::K4).unwrap();
    let t = m.translate(0x1234_5678).unwrap();
    assert_eq!((t.virt, t.frame, t.size), (0x1234_5000, 0x9234_5000, Size::K4));
    assert_eq!(t.phys(0x1234_5678), 0x9234_5678);
    assert_eq!(m.translate(0x1200_0000).unwrap().size, Size::M2, "the neighbours kept their size");
    assert_eq!(m.split(0x1234_5678, Size::G1), Ok(()), "already smaller is not an error");
    assert_eq!(m.split(0x1_0000_0000, Size::K4), Err(Error::Mapped), "nothing mapped there");
}

#[test]
fn replace_keeps_the_neighbours() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, true);
    m.map_range(0x4000_0000, 0x4000_0000, 0x40_0000, Prot::RAM).unwrap();
    assert_eq!(sizes(&m), vec![(0x4000_0000, Size::M2), (0x4020_0000, Size::M2)]);
    // One 4 KiB page of uncached device inside the first 2 MiB page.
    m.replace_range(0x4000_0000, 0xFEC0_0000, 0x1000, Prot::DEVICE, Size::M2).unwrap();
    let s = sizes(&m);
    assert_eq!(s.len(), 1 + 511 + 1, "the split left every page of it mapped");
    assert_eq!(s[0], (0x4000_0000, Size::K4));
    assert_eq!(s[1], (0x4000_1000, Size::K4));
    assert_eq!(s[512], (0x4020_0000, Size::M2));
    assert_eq!(m.translate(0x4000_0000).unwrap().cache(), Cache::Uncached);
    assert_eq!(m.translate(0x4000_0000).unwrap().frame, 0xFEC0_0000);
    assert_eq!(m.translate(0x4000_1000).unwrap().frame, 0x4000_1000);
    assert_eq!(m.translate(0x4000_1000).unwrap().cache(), Cache::WriteBack);
    // Replacing a whole page of the same size leaves the table the same shape.
    m.replace_range(0x4020_0000, 0x4020_0000, 0x20_0000, Prot::DEVICE, Size::M2).unwrap();
    assert_eq!(sizes(&m).len(), 1 + 511 + 1);
    assert_eq!(m.translate(0x4020_0000).unwrap().cache(), Cache::Uncached);
    // Where the new mapping is coarser than the old ones, the small pages go.
    m.replace_range(0x4000_0000, 0xFEC0_0000, 0x20_0000, Prot::DEVICE, Size::M2).unwrap();
    assert_eq!(sizes(&m), vec![(0x4000_0000, Size::M2), (0x4020_0000, Size::M2)]);
}

#[test]
fn pat_selects_the_memory_types() {
    let _p = Pge::locked();
    assert_eq!(paging::IA32_PAT, 0x0007_0401_0007_0406);
    assert_eq!(paging::PAT_TABLE, [0x06, 0x04, 0x07, 0x00, 0x01, 0x04, 0x07, 0x00]);
    // 02H, 03H and anything from 08H up are reserved: a wrmsr of a table holding
    // one of them faults, so check every entry against the six legal encodings.
    for &pa in &paging::PAT_TABLE {
        assert!(paging::MT_VALID.contains(&pa), "PAT entry holds {pa:#04x}");
        assert!(pa & 0xF8 == 0, "PAT entry {pa:#04x} uses the reserved high bits");
    }
    assert_eq!(paging::MT_UC_MINUS, 0x07, "uncached-minus is 07H, not 02H");
    assert_eq!(paging::IA32_PAT.to_le_bytes(), paging::PAT_TABLE);
    for (cache, index) in [
        (Cache::WriteBack, 0),
        (Cache::WriteThrough, 1),
        (Cache::UncachedMinus, 2),
        (Cache::Uncached, 3),
        (Cache::WriteCombine, 4),
    ] {
        for size in [Size::K4, Size::M2, Size::G1] {
            let e = Prot::new(cache, true, false).entry(size);
            assert_eq!(paging::pat_index(e, size), index, "{cache:?} at {size:?}");
            assert_eq!(paging::cache_of(e, size), cache);
            assert_eq!(paging::PAT_TABLE[index], cache.memory_type());
            assert_eq!(e & paging::PRESENT, paging::PRESENT);
            assert_eq!(e & !(size.frame_mask() | size.flag_mask()), 0, "{cache:?} at {size:?}");
            assert_eq!(e & size.flag_mask(), e, "{cache:?} at {size:?} is all flags");
        }
    }
    // Write combining needs bit 7 of a 4 KiB entry and bit 12 of a large one.
    assert_eq!(Cache::WriteCombine.bits(Size::K4), paging::WC_4K);
    assert_eq!(Cache::WriteCombine.bits(Size::M2), paging::PAT_LARGE);
    assert_eq!(Prot::FRAMEBUFFER.entry(Size::M2) & paging::WC_LARGE, paging::WC_LARGE);
    assert_eq!(Cache::WriteCombine.bits(Size::K4) & paging::PCD, 0);
    assert_eq!(Cache::Uncached.bits(Size::G1), paging::PCD | paging::PWT);
    assert_eq!(Cache::WriteBack.bits(Size::M2), 0);
}

#[test]
fn the_pat_table_is_what_a_core_gets_only_after_loading_it() {
    let _p = Pge::locked();
    // The value is only useful if somebody writes it to the MSR, so pin the
    // index to the one msr.rs names: load_pat and the boot path cannot drift.
    assert_eq!(paging::MSR_PAT, msr::IA32_PAT, "the index load_pat writes");
    let _load: unsafe fn() = paging::load_pat;
    // Every entry a legal encoding, and entry 4 - the one Prot::FRAMEBUFFER
    // selects - is write-combining in our table.
    for (i, &e) in paging::IA32_PAT.to_le_bytes().iter().enumerate() {
        assert!(paging::MT_VALID.contains(&e), "PAT entry {i} holds {e:#04x}");
    }
    assert_eq!(paging::IA32_PAT.to_le_bytes()[4], paging::MT_WC, "PAT4 must be WC");
    // What the core has until load_pat runs: reset PAT4 is WB, so a WC mapping
    // is a WB mapping and the frame buffer is cached. This is the difference
    // load_pat makes, so say what it is in the check.
    const PAT_RESET: [u8; 8] = [0x06, 0x04, 0x06, 0x00, 0x06, 0x04, 0x06, 0x00];
    assert_eq!(PAT_RESET[4], paging::MT_WB, "reset PAT4 is write-back");
    assert_ne!(paging::IA32_PAT.to_le_bytes(), PAT_RESET, "the table we want is not the reset table");
}

fn kernel() -> KernelMap<'static> {
    KernelMap {
        ram: &FREE,
        text: (0x0100_1000, 0x0108_0000),
        rodata: (0x0108_0000, 0x010C_0000),
        data: (0x010C_0000, 0x0114_0000),
        fb: Some((0xC000_0000, 0xC080_0000)),
        devices: &[
            (0xFEE0_0000, 0xFEE0_1000),
            (0xFEC0_0000, 0xFEC0_1000),
            (0xFED0_0000, 0xFED0_1000),
            (0xE000_0000, 0xE100_0000),
        ],
        holes: &[],
        gigabyte: true,
    }
}

#[test]
fn kernel_map_policy() {
    let _p = Pge::locked();
    let mut be = Mem::new(4096);
    let cr3 = paging::build_kernel_map(&mut be, &kernel()).unwrap();
    assert_eq!(cr3 % paging::PAGE, 0);
    let mut m = Mapper::new(&mut be, cr3, true);

    // The null page stays empty, so a null pointer faults instead of reading.
    assert_eq!(m.translate(0), None);
    assert_eq!(m.translate(0x0FFF), None);
    assert_eq!(m.unmap(0, 1), Ok(()));
    assert!(m.translate(0x10_0000).is_some(), "the RAM above the first megabyte is mapped");

    let text = m.translate(0x0100_1000).unwrap();
    assert_eq!(text.size, Size::K4, "a 2 MiB page would cover the gap below it");
    assert!(text.exec() && !text.writable() && text.cache() == Cache::WriteBack);
    assert_eq!(text.frame, 0x0100_1000);
    let rodata = m.translate(0x0108_0000).unwrap();
    assert!(!rodata.exec() && !rodata.writable() && rodata.frame == 0x0108_0000);
    let data = m.translate(0x0110_0000).unwrap();
    assert!(data.writable() && !data.exec() && data.frame == 0x0110_0000);
    assert_eq!(m.translate(0x0113_FFFF).unwrap().virt, 0x0113_F000, "the data section ends here");
    assert_eq!(m.translate(0x0114_0000), None, "nothing is mapped past it");

    let ram = m.translate(0x0200_0000).unwrap();
    assert_eq!((ram.virt, ram.frame, ram.size), (0x0200_0000, 0x0200_0000, Size::M2));
    assert!(ram.writable() && !ram.exec() && ram.cache() == Cache::WriteBack);

    let fb = m.translate(0xC040_0000).unwrap();
    assert_eq!((fb.cache(), fb.size, fb.frame), (Cache::WriteCombine, Size::M2, 0xC040_0000));
    assert!(fb.writable() && !fb.exec());

    for &device in kernel().devices {
        let t = m.translate(device.0).unwrap();
        assert_eq!(t.cache(), Cache::Uncached, "{device:?}");
        assert!(!t.exec() && t.writable(), "{device:?}");
    }
    // A device page inside RAM took only its own 4 KiB: the rest of the 2 MiB
    // page it came from is still mapped write-back.
    let ioapic = m.translate(0xFEC0_0000).unwrap();
    assert_eq!((ioapic.size, ioapic.cache()), (Size::K4, Cache::Uncached));
    let ram = m.translate(0xFEC0_1000).unwrap();
    assert_eq!((ram.size, ram.cache(), ram.frame, ram.writable()), (Size::K4, Cache::WriteBack, 0xFEC0_1000, true));

    assert!(m.translate(0x0A00_0000).is_none(), "the initrd stays unmapped");
    assert!(m.translate(0x09B0_0000).is_none(), "the BootInfo block stays unmapped");
    assert!(m.translate(0x1_0020_0000).is_some(), "memory above 4 GiB is mapped");
    assert!(m.translate(0x1_002A_0000).is_none());
}

#[test]
fn kernel_map_keeps_page_zero_empty_even_when_ram_covers_it() {
    let _p = Pge::locked();
    let ram = [(0u64, 0x0020_0000u64)];
    let p = KernelMap {
        ram: &ram,
        text: (0x0010_0000, 0x0010_4000),
        rodata: (0x0010_4000, 0x0010_8000),
        data: (0x0010_8000, 0x0011_0000),
        fb: None,
        devices: &[],
        holes: &[],
        gigabyte: false,
    };
    let mut be = Mem::new(64);
    let cr3 = paging::build_kernel_map(&mut be, &p).unwrap();
    let m = Mapper::new(&mut be, cr3, false);
    assert_eq!(m.translate(0), None);
    assert_eq!(m.translate(0x0FFF), None);
    let first = m.translate(0x1000).unwrap();
    assert_eq!((first.size, first.frame), (Size::K4, 0x1000), "4 KiB pages, not one 2 MiB page");
    assert_eq!(m.translate(0x10_0000).unwrap().cache(), Cache::WriteBack);
    assert_eq!(m.translate(0x0020_0000), None, "the RAM range ended there");
    assert_eq!(m.translate(0x0010_0000).unwrap().size, Size::K4, "the kernel text is its own page");
}

#[test]
fn kernel_map_never_writes_and_executes() {
    let _p = Pge::locked();
    let mut be = Mem::new(4096);
    let cr3 = paging::build_kernel_map(&mut be, &kernel()).unwrap();
    let m = Mapper::new(&mut be, cr3, true);
    let all = mapped(&m);
    assert!(all.len() > 2000, "only {} mappings", all.len());
    let mut covered = 0u64;
    for x in &all {
        assert!(!(x.writable() && x.exec()), "{x:?} is both writable and executable");
        assert!(!x.user(), "{x:?} is open to programs");
        assert_eq!(x.entry & !(x.size.frame_mask() | x.size.flag_mask()), 0, "{x:?} has bits outside the address and flags");
        assert_eq!(x.end() % x.bytes(), 0);
        covered += x.bytes();
    }
    assert!(covered >= 4090 * 0x10_0000, "only {covered} bytes mapped");
    // The same walk seen through translate agrees with the walk.
    for x in all.iter().take(50) {
        let t = m.translate(x.virt).unwrap();
        assert_eq!((t.virt, t.frame, t.size, t.entry), (x.virt, x.frame, x.size, x.entry));
    }
}

#[test]
fn out_of_frames_is_an_error() {
    let _p = Pge::locked();
    let mut be = Mem::new(2);
    assert_eq!(paging::build_kernel_map(&mut be, &kernel()), Err(Error::NoFrames));

    let mut be = Mem::new(4);
    let mut m = mapper(&mut be, false);
    assert_eq!(m.map_4k(0x1000, 0x1000, Prot::DATA), Err(Error::NoFrames));
    assert_eq!(m.translate(0x1000), None, "a half-built walk maps nothing");
    assert_eq!(m.map_4k(0x1000, 0x1000, Prot::DATA), Err(Error::NoFrames), "the frames are all spent");

    let mut be = Mem::new(4);
    let mut m = mapper(&mut be, true);
    m.map_2m(0x4000_0000, 0x4000_0000, Prot::RAM).unwrap();
    assert_eq!(m.map_2m(0x4020_0000, 0x4020_0000, Prot::RAM), Ok(()), "same 1 GiB window, no new table");
    assert_eq!(m.map_2m(0x8000_0000, 0x8000_0000, Prot::RAM), Err(Error::NoFrames));
    assert_eq!(m.translate(0x4000_0000).unwrap().size, Size::M2, "what was mapped stays");
}

#[test]
fn unmap_rounds_out_and_frees_empty_tables() {
    let _p = Pge::locked();
    let mut be = Mem::new(512);
    let mut m = mapper(&mut be, true);
    let frames = m.backend().left();
    m.map_range(0x1000, 0x4000_1000, 0x2_0000, Prot::DATA).unwrap();
    assert_eq!(m.backend().used(frames), 3);
    m.unmap(0x1000, 0x0FFF).unwrap();
    assert_eq!(m.translate(0x1000), None);
    assert!(m.translate(0x2000).is_some());
    m.unmap(0x1000, 0x2_0000).unwrap();
    assert_eq!(m.translate(0x3_0000), None);
    assert_eq!(m.backend().left(), frames, "the tables came back, the root did not");
    assert_eq!(sizes(&m).len(), 0);
}

#[test]
fn bump_allocator_walks_its_ranges() {
    let _p = Pge::locked();
    let ranges = [(0x0010_0000u64, 0x0010_1000u64), (0x0020_0000, 0x0020_3000), (0x0030_0000, 0x0030_0000)];
    let mut be = paging::Bump::new(&ranges);
    assert_eq!(be.take(), Some(0x0010_0000));
    assert_eq!(be.take(), Some(0x0020_0000));
    assert_eq!(be.take(), Some(0x0020_1000));
    assert_eq!(be.take(), Some(0x0020_2000));
    assert_eq!(be.take(), None, "the empty range is skipped and there is nothing after it");
    assert_eq!(be.take(), None);

    let low = [(0u64, 0x4000u64)];
    let mut be = paging::Bump::new(&low);
    assert_eq!(be.take(), Some(0x1000), "frame zero is never offered");
    assert_eq!(be.take(), Some(0x2000));
    assert_eq!(be.take(), Some(0x3000));
    assert_eq!(be.take(), None);
}


// Sharing a table between cores.

/// Records every shootdown the mapper reports, to check range and core set.
/// The hook is held by &mut for the mapper's life, so the test reads through
/// a second handle to the same log.
#[derive(Clone, Default)]
struct Shoot(Rc<RefCell<Vec<(u64, u64, u64)>>>);

impl paging::Shootdown for Shoot {
    fn flush(&self, cores: u64, start: u64, len: u64) {
        self.0.borrow_mut().push((cores, start, len));
    }
}

impl Shoot {
    fn take(&self) -> Vec<(u64, u64, u64)> {
        core::mem::take(&mut *self.0.borrow_mut())
    }
}

/// A hook for the mapper and a handle to read its log.
fn shoot() -> (Shoot, Shoot) {
    let s = Shoot::default();
    let c = s.clone();
    (s, c)
}

fn shared<'a>(
    be: &'a mut Mem,
    core: u8,
    mask: u64,
    hook: &'a mut dyn paging::Shootdown,
) -> Mapper<'a, Mem> {
    let root = be.take().expect("a frame for the root table");
    let mut m = Mapper::shared(be, root, false, core, mask, hook);
    m.zero_table(root);
    m
}

/// The flush counters, so the mask and the core never clutter an assert.
fn counts(m: &Mapper<'_, Mem>) -> (u64, u64, u64, u64) {
    let t = m.tlb();
    (t.invlpg, t.full, t.told, t.lost)
}

#[test]
fn shootdown_reports_the_range_and_the_other_cores() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let (mut rec, log) = shoot();
    let mut m = shared(&mut be, 0, 0b1101, &mut rec);

    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    assert_eq!(counts(&m), (0, 0, 0, 0), "a first mapping flushes nothing");
    assert!(log.take().is_empty());

    // Taking a mapping away flushes this core and tells the others, never self.
    m.unmap(0x1000, 0x1000).unwrap();
    assert_eq!(log.take(), vec![(0b1100, 0x1000, 0x1000)]);
    assert_eq!(counts(&m), (1, 0, 1, 0));

    // Narrowing an entry and replacing it with another present entry are
    // changes too and go the same way.
    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    m.protect(0x1000, Prot::RODATA).unwrap();
    assert_eq!(log.take(), vec![(0b1100, 0x1000, 0x1000)]);
    assert_eq!(counts(&m), (2, 0, 2, 0));
    m.replace_range(0x1000, 0x3000, 0x1000, Prot::RODATA, Size::K4).unwrap();
    assert_eq!(log.take(), vec![(0b1100, 0x1000, 0x1000)]);
    assert_eq!(m.translate(0x1000).unwrap().frame, 0x3000);

    // Splitting a big page: the whole span has to leave every TLB that holds
    // it, even though only one 4 KiB copy changes.
    m.map_2m(0x4000_0000, 0x8000_0000, Prot::RAM).unwrap();
    assert!(log.take().is_empty(), "a first mapping is not a change");
    m.map_4k(0x4000_5000, 0x9000, Prot::DATA).unwrap();
    assert_eq!(log.take(), vec![(0b1100, 0x4000_0000, 0x20_0000)]);
    assert_eq!(counts(&m), (5, 0, 4, 0), "unmap, protect, replace, split: five flushes, four calls");
    assert_eq!(m.tlb().lost, 0, "nothing went unreported");

    // The running core joins the mask and is never in the reported set.
    m.on_core(3);
    m.unmap(0x4000_0000, 0x20_0000).unwrap();
    assert_eq!(log.take(), vec![(0b0101, 0x4000_0000, 0x20_0000)]);
    let t = m.tlb();
    assert_eq!((t.invlpg, t.full), (5, 1), "512 copies are past the threshold");
}

#[test]
fn a_local_mask_needs_no_shootdown_and_a_lost_one_is_counted() {
    let _p = Pge::locked();
    // An ordinary mapper: this core alone, changes flush here and call nobody.
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    m.unmap(0x1000, 0x1000).unwrap();
    assert_eq!(counts(&m), (1, 0, 0, 0), "one local flush, nobody to tell");

    // A shared mapper whose mask is this core alone: the hook is never built
    // into the call at all.
    let (mut rec, log) = shoot();
    let mut m = shared(&mut be, 1, 0b10, &mut rec);
    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    m.unmap(0x1000, 0x1000).unwrap();
    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    m.protect(0x1000, Prot::RODATA).unwrap();
    assert!(log.take().is_empty(), "no hook call when only the local core is in the mask");
    assert_eq!(counts(&m), (2, 0, 0, 0), "flushed here, nobody to tell");

    // A wider mask with nobody to tell about it must be loud, not silent.
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    m.live_on(0b1111);
    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    m.unmap(0x1000, 0x1000).unwrap();
    assert_eq!(counts(&m), (1, 0, 0, 1), "a change that left stale TLBs behind");
}

#[test]
fn the_flush_threshold_chooses_invlpg_or_a_full_flush() {
    let _p = Pge::locked();
    assert_eq!(paging::flush_plan(1), Flush::Pages(1), "any change costs at least one invlpg");
    assert_eq!(paging::flush_plan(4096), Flush::Pages(1));
    let edge = paging::FULL_FLUSH as u64 * 4096;
    assert_eq!(paging::flush_plan(edge), Flush::Pages(paging::FULL_FLUSH));
    assert_eq!(paging::flush_plan(edge + 1), Flush::Full, "past 32 pages a reload is cheaper");
    assert_eq!(paging::flush_plan(0x20_0000), Flush::Full, "a 2 MiB range is 512 pages of it");
    assert_eq!(paging::flush_plan(0x21_0000), Flush::Full);

    // Exactly at the threshold: one invlpg each, no full flush, and the other
    // core hears about the whole batch at once.
    let mut be = Mem::new(64);
    let (mut rec, log) = shoot();
    let mut m = shared(&mut be, 0, 0b11, &mut rec);
    for k in 0..paging::FULL_FLUSH as u64 {
        m.map_4k(0x1000 + k * 0x1000, 0x8000_0000 + k * 0x1000, Prot::DATA).unwrap();
    }
    assert_eq!(counts(&m), (0, 0, 0, 0), "first mappings cost nothing to make known");
    m.unmap(0x1000, paging::FULL_FLUSH as u64 * paging::PAGE).unwrap();
    assert_eq!(
        log.take(),
        vec![(0b10, 0x1000, paging::FULL_FLUSH as u64 * paging::PAGE)],
        "one shootdown for the batch"
    );
    assert_eq!(counts(&m), (32, 0, 1, 0));

    // Past it: the remembered invlpgs give way to one reload of the context,
    // and the range reported still covers everything.
    for k in 0..40u64 {
        m.map_4k(0x1000 + k * 0x1000, 0x8000_0000 + k * 0x1000, Prot::DATA).unwrap();
    }
    m.unmap(0x1000, 40 * 0x1000).unwrap();
    assert_eq!(log.take(), vec![(0b10, 0x1000, 40 * 0x1000)]);
    assert_eq!(counts(&m), (32, 1, 2, 0), "a full flush replaces the invlpgs");
}

#[test]
fn one_long_unmap_is_one_shootdown_and_frees_its_tables_after() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let (mut rec, log) = shoot();
    let mut m = shared(&mut be, 0, 0b11, &mut rec);
    let after_root = m.backend().left();
    for k in 0..1000u64 {
        m.map_4k(0x1_0000 + k * 0x1000, 0x8000_0000 + k * 0x1000, Prot::DATA).unwrap();
    }
    assert_eq!(counts(&m), (0, 0, 0, 0), "first mappings flush nothing");
    assert_eq!(after_root - m.backend().left(), 4, "a pointer table, a directory, two page tables");
    m.unmap(0x1_0000, 1000 * 0x1000).unwrap();
    assert_eq!(log.take(), vec![(0b10, 0x1_0000, 1000 * 0x1000)], "one interrupt, not a thousand");
    assert_eq!(m.backend().left(), after_root, "emptied tables come back, after the flush");
}

#[test]
fn an_entry_a_second_core_reads_is_old_or_new_never_mixed() {
    let _p = Pge::locked();
    // A second thread plays the hardware walker, or a translate on another
    // core: it reads one entry over and over while this one replaces it. Every
    // value it can see is the whole old entry, the whole new one, or zero for
    // the moment in between. A mixture would mean a store that tore.
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    let va = 0x1234_5000u64;
    m.map_4k(va, 0x0BAD_0000, Prot::DATA).unwrap();
    // Frames come off the list in order: root, pointer table, directory, table.
    // Unmap gives them back in the same order, so the table stays frame 4.
    let slot = ((va >> 12) & 0x1FF) as usize;
    let word = m.backend().page(4 * paging::PAGE).wrapping_add(slot) as usize;
    let ent_a = Prot::DATA.entry(Size::K4) | 0x0BAD_0000;
    let ent_b = Prot::RODATA.entry(Size::K4) | 0x0C0D_0000;

    struct Ptr(usize);
    unsafe impl Send for Ptr {}
    let stop = Arc::new(AtomicBool::new(false));
    let reader_stop = Arc::clone(&stop);
    let reader = std::thread::spawn(move || {
        let word = Ptr(word);
        let word = unsafe { &*(word.0 as *const AtomicU64) };
        let (mut zero, mut a, mut b) = (false, false, false);
        let mut mixed = Vec::new();
        while !reader_stop.load(Ordering::Relaxed) {
            let v = word.load(Ordering::Acquire);
            if v == 0 {
                zero = true;
            } else if v == ent_a {
                a = true;
            } else if v == ent_b {
                b = true;
            } else {
                mixed.push(v);
                break;
            }
        }
        (mixed, zero, a, b)
    });

    for _ in 0..2000 {
        m.unmap(va, 1).unwrap();
        m.map_4k(va, 0x0C0D_0000, Prot::RODATA).unwrap();
        m.unmap(va, 1).unwrap();
        m.map_4k(va, 0x0BAD_0000, Prot::DATA).unwrap();
        std::thread::yield_now();
    }
    stop.store(true, Ordering::Relaxed);
    let (mixed, zero, a, b) = reader.join().expect("the reader survived");
    assert!(mixed.is_empty(), "the walker saw a torn entry: {mixed:x?}");
    assert!(a, "the walker never settled on the old entry");
    assert!(b && zero, "the walker never raced the changes: saw zero={zero}, ent_b={b}");
    assert_eq!(m.translate(va).unwrap().entry, ent_a, "the last word is a whole entry");
}

#[test]
fn share_kernel_from_copies_the_kernel_half_to_a_fresh_root() {
    let _p = Pge::set(false);
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    // A kernel-half address, and not the hole: 1 << 47 is the first address
    // no access can name, which is what D42 is about.
    let k = paging::KERNEL_NEGATIVE_FIRST + 0x20_0000;
    m.map_2m(k, 0x8000_0000, Prot::TEXT).unwrap();
    m.map_4k(0x1000, 0x2000, Prot::DATA).unwrap();
    let source = m.root();
    let text_entry = m.translate(k).unwrap().entry;

    let fresh = m.share_kernel_from(source).unwrap();
    assert_ne!(fresh, source);
    let _ = m;
    let mut u = Mapper::new(&mut be, fresh, false);
    let t = u.translate(k).unwrap();
    assert_eq!((t.virt, t.frame, t.size), (k, 0x8000_0000, Size::M2));
    assert_eq!(t.entry, text_entry, "the kernel half is the very same tables");
    assert_eq!(u.translate(0x1000), None, "the old user half did not come");
    assert_eq!(counts(&u), (0, 0, 0, 0), "a root no core has loaded needs no flush");

    u.map_4k(0x1000, 0x9000, Prot::DATA).unwrap();
    assert_eq!(u.translate(0x1000).unwrap().frame, 0x9000);
    assert_eq!(counts(&u), (0, 0, 0, 0), "a fresh mapping is not a change");
    let old = u.backend().left();
    let _ = u;
    let m2 = Mapper::new(&mut be, source, false);
    assert_eq!(m2.translate(0x1000).unwrap().frame, 0x2000, "the user halves stay apart");
    assert_eq!(m2.backend().left(), old, "the copy cost one frame");

    let mut tight = Mem::new(2);
    let only = tight.take().unwrap();
    let mut one = Mapper::new(&mut tight, only, false);
    assert_eq!(one.share_kernel_from(only), Err(Error::NoFrames), "the root is a frame like any other");
}

#[test]
fn cr3_carries_the_context_id_and_the_no_flush_hint() {
    let _p = Pge::locked();
    assert_eq!(paging::cr3_for(0x1000, 0, false), 0x1000);
    assert_eq!(paging::cr3_for(0x1000, 0xFFF, true), 0x1000 | 0xFFF | (1 << 63));
    let mut be = Mem::new(4);
    let mut m = mapper(&mut be, false);
    assert_eq!(m.cr3(), m.root(), "no context by default");
    m.set_pcid(0x1F07);
    assert_eq!(m.pcid(), 0xF07, "twelve bits, the rest of the word is the table");
    assert_eq!(m.cr3(), m.root() | 0xF07);
    assert_eq!(m.cr3_keep(), m.root() | 0xF07 | (1 << 63));
    assert_eq!(m.cr3() & paging::CR3_NO_FLUSH, 0, "a load that must flush never sets bit 63");
}

#[test]
fn kernel_only_walks_every_entry_it_trusts() {
    let _p = Pge::set(false);
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Ok(()), "an empty table breaks nothing");
    assert_eq!(m.broken_mapping_in(KernelWindow::high_only()), None);
    let k = paging::KERNEL_NEGATIVE_FIRST + 0x20_0000;
    m.map_2m(k, 0, Prot::TEXT).unwrap();
    m.replace_range(k + 0x1000, 0x1000, 0x1000, Prot::DATA, Size::K4).unwrap();
    m.replace_range(k + 0x2000, 0x2000, 0x1000, Prot::RODATA.global(), Size::K4).unwrap();
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Ok(()));

    m.map_4k(0x1000, 0x3000, Prot::DATA).unwrap();
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Err(Error::Policy));
    assert_eq!(m.broken_mapping_in(KernelWindow::high_only()).map(|f| (f.virt, f.why)), Some((0x1000, Bad::UserHalf)));
    m.unmap(0x1000, 0x1000).unwrap();
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Ok(()));

    m.replace_range(k + 0x3000, 0x4000, 0x1000, Prot::TEXT.user(), Size::K4).unwrap();
    assert_eq!(m.broken_mapping_in(KernelWindow::high_only()).map(|f| (f.virt, f.why)), Some((k + 0x3000, Bad::User)));
    m.replace_range(k + 0x4000, 0x5000, 0x1000, Prot { write: true, ..Prot::TEXT }, Size::K4).unwrap();
    assert_eq!(m.broken_mapping_in(KernelWindow::high_only()).map(|f| (f.virt, f.why)), Some((k + 0x3000, Bad::User)), "the first one");
    m.unmap(k + 0x3000, 0x1000).unwrap();
    assert_eq!(m.broken_mapping_in(KernelWindow::high_only()).map(|f| (f.virt, f.why)), Some((k + 0x4000, Bad::WriteExec)));
    m.unmap(k + 0x4000, 0x1000).unwrap();
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Ok(()));

    // A device page is writable and uncached but never executable, and the
    // walk is fine with it: it is the executable half of W+X the rule is about.
    m.replace_range(k + 0x5000, 0xFEC0_0000, 0x1000, Prot::DEVICE, Size::K4).unwrap();
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Ok(()));
}

// D35: the global bit, and what it means while CR4.PGE is clear.

#[test]
fn a_global_mapping_only_writes_the_bit_once_the_core_honours_it() {
    // The stage 3 core turns CR4.PGE on at boot, so the suite cannot assume a
    // value: pin it clear for this test and let the entry speak for itself. An
    // entry asking to be global must come out without the bit while the core
    // ignores it, or it would claim a property the flush does not honour.
    let _p = Pge::set(false);
    assert!(!paging::global_pages_enabled());
    let g = Prot::RODATA.global();
    assert_eq!(g.entry(Size::K4) & paging::GLOBAL, 0, "the bit is not written while PGE is off");
    assert_eq!(g.entry(Size::M2) & paging::GLOBAL, 0);
    // The request itself survives, so the entry is still recognised as the
    // one that wants to be global by whichever flush rule applies.
    assert!(g.global);
    // A mapping that is not asked to be global is unaffected either way.
    assert_eq!(Prot::TEXT.entry(Size::K4) & paging::GLOBAL, 0);
    assert_eq!(paging::GLOBAL, 1 << 8, "the global bit is bit 8 of the entry");
}

/// The hole between the halves is not a place to map. Entries there sit in
/// PML4 slots no linear address reaches: the walk would find them and the
/// MMU would never ask, so a bug in a caller would read as an empty kernel.
#[test]
fn the_non_canonical_hole_refuses_a_mapping_rather_than_hiding_it() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let mut m = mapper(&mut be, false);
    let hole = paging::NON_CANONICAL_FIRST;
    assert_eq!(hole, 1u64 << 47);
    assert_eq!(paging::KERNEL_NEGATIVE_FIRST, u64::MAX - (1u64 << 47) + 1, "the negative half is the top of the address space");
    assert!(!paging::canonical(hole));
    assert!(!paging::canonical(hole + 0x1000));
    assert!(!paging::canonical(paging::KERNEL_NEGATIVE_FIRST - 0x1000));
    assert!(paging::canonical(hole - 0x1000), "the last page below the hole is fine");
    assert!(paging::canonical(paging::KERNEL_NEGATIVE_FIRST), "the negative half is canonical");
    // In, across and out of the hole, on every entry point.
    assert_eq!(m.map_4k(hole, 0x1000, Prot::DATA), Err(Error::OutOfRange));
    assert_eq!(m.map_2m(hole + 0x20_0000, 0x20_0000, Prot::DATA), Err(Error::OutOfRange));
    assert_eq!(m.map_range(hole, 0x1000, 0x1000, Prot::DATA), Err(Error::OutOfRange));
    assert_eq!(m.unmap(hole, 0x1000), Err(Error::OutOfRange), "unmapping the hole says so too");
    // The last page of the low half is not the hole, and the check lets it
    // through: 1 << 47 is the first rejected address, not the last accepted.
    assert!(m.map_2m(hole - 0x20_0000, 0x20_0000, Prot::DATA).is_ok(), "the boundary is exclusive");
    let t = m.translate(hole - 0x1000).unwrap();
    assert_eq!((t.frame & !(0x20_0000 - 1), t.size), (0x20_0000, Size::M2));
    // And the walk reports nothing from the hole itself: the only thing the
    // table holds is the page below it, which a high-only window names as a
    // user mapping. An entry built in the hole would have been reported at a
    // hole address, and no access can ever fault there.
    let f = m.broken_mapping_in(KernelWindow::high_only()).unwrap();
    assert_eq!((f.virt, f.why), (hole - 0x20_0000, Bad::UserHalf));
    assert!(!paging::first_hole_address(f.virt), "the fault address is a real one");
}

/// NEW-2: the boot check has to pass on the map the boot builder makes, which
/// is an identity map of the low half. Under the bare rule every RAM page it
/// produces reads as a user mapping, so the documented end-of-boot call could
/// never be made on it, and the suite had to test the policy on a map the boot
/// does not build.
#[test]
fn the_kernel_check_accepts_the_identity_map_the_boot_builder_makes() {
    let _p = Pge::locked();
    let mut be = Mem::new(4096);
    let cr3 = paging::build_kernel_map(&mut be, &kernel()).unwrap();
    let m = Mapper::new(&mut be, cr3, false);
    // The same map fails the strict rule, which is the point: the low half is
    // full of kernel pages here, and only a kernel that has left them behind
    // can be checked that way.
    assert_eq!(m.kernel_only(KernelWindow::high_only()), Err(Error::Policy));
    let first = m.broken_mapping_in(KernelWindow::high_only()).unwrap();
    assert!(first.virt < (1u64 << 47), "the complaint is a low identity mapping at {:x}", first.virt);
    // The window on this fixture is the identity run up to the top of RAM,
    // which is above the frame buffer and the device windows and so covers
    // everything the boot map built. With it, the check passes over every
    // entry in the table - which is the call boot wants to make.
    let ram_top = 0x1_002A_0000;
    assert_eq!(ram_top, FREE.iter().map(|r| r.1).max().unwrap(), "the fixture's ranges are start and end");
    assert_eq!(m.kernel_only(KernelWindow::identity(ram_top)), Ok(()));
    // Short of the frame buffer, the same map fails: the window has to reach
    // past every kernel mapping, not merely be low.
    assert_eq!(m.kernel_only(KernelWindow::identity(0xBFFF_F000)), Err(Error::Policy));
    // And the window is not a floor: a range above the top is outside it even
    // if everything below is inside, which is why the memory above 4 GiB in
    // this fixture forces the top up to ram_top rather than to 4 GiB.
    assert_eq!(m.kernel_only(KernelWindow::identity(0x0FFF_F000)), Err(Error::Policy));
}

// The AP trampoline page (tramp_page.rs).

fn map_of(ds: &[[u8; STRIDE]]) -> Vec<u8> {
    ds.iter().flat_map(|d| d.iter().copied()).collect()
}

#[test]
fn the_trampoline_page_is_the_highest_free_page_below_the_ebda() {
    let _p = Pge::locked();
    use super::tramp_page::{pick_page, HIGH};
    // The full Wyse-like map has no conventional memory below 1 MiB at all
    // (page 0 reserved, the rest boot-services), so there is no page.
    assert_eq!(pick_page(&uefi_map(), STRIDE), None);
    // The common OVMF layout: conventional 0..0xA0000 minus page 0 users.
    let m = map_of(&[desc(memmap::T_CONVENTIONAL, 0, 0xA0, memmap::A_WB)]);
    assert_eq!(pick_page(&m, STRIDE), Some(HIGH - 0x1000), "clipped at the EBDA, not 0x9F000 itself");
    // Page 0 alone is never chosen: the IVT and BDA live there.
    let m = map_of(&[desc(memmap::T_CONVENTIONAL, 0, 1, memmap::A_WB)]);
    assert_eq!(pick_page(&m, STRIDE), None);
    // Of two ranges the higher wins, whatever the order in the map.
    let m = map_of(&[
        desc(memmap::T_CONVENTIONAL, 0x1_0000, 0x10, memmap::A_WB),
        desc(memmap::T_CONVENTIONAL, 0x1000, 0x7, memmap::A_WB),
    ]);
    assert_eq!(pick_page(&m, STRIDE), Some(0x1_F000));
    // Other kinds below 1 MiB are not RAM the kernel may take.
    let m = map_of(&[
        desc(memmap::T_BS_CODE, 0x8_0000, 0x1F, memmap::A_WB),
        desc(memmap::T_ACPI_NVS, 0x7_0000, 0x10, memmap::A_WB),
        desc(memmap::T_CONVENTIONAL, 0x2000, 0x2, memmap::A_WB),
    ]);
    assert_eq!(pick_page(&m, STRIDE), Some(0x3000));
    // Conventional memory above the window does not count.
    let m = map_of(&[desc(memmap::T_CONVENTIONAL, 0x10_0000, 0x100, memmap::A_WB)]);
    assert_eq!(pick_page(&m, STRIDE), None);
    // A range straddling the top is clipped, not dropped.
    let m = map_of(&[desc(memmap::T_CONVENTIONAL, 0x9_0000, 0x80, memmap::A_WB)]);
    assert_eq!(pick_page(&m, STRIDE), Some(0x9_E000));
}

// The app window and the root slot its directory hangs from (stage 3: every
// program with its own page tables). The shared memory layer numbers one
// directory's slots from the bottom of the window, so the base and the walk
// have to agree on the index. These three tests are the whole argument for
// moving the Intel window from 2^38 to 2^39.

const GIB: u64 = 1 << 30;
/// Where the Intel app window lives: three rules at once - a whole number of
/// root entries, 256 of them below the hole, and ring 3 reachable.
const WINDOW_BASE: u64 = 0x80_0000_0000;
const WINDOW_SLOTS: usize = 256;

fn put(be: &Mem, frame: u64, at: usize, entry: u64) {
    unsafe { core::ptr::write(be.page(frame).add(at), entry) }
}

// A `Mapper` borrows the allocator, so a test that also reads the tables the
// allocator owns cannot hold one: these two make one call each.

/// One `ensure_root_table` call on a mapper that does not claim to be the boot
/// table - which is how boot code itself would claim a slot.
fn claim(be: &mut Mem, root: u64, i: usize) -> core::result::Result<bool, Error> {
    Mapper::new(be, root, false).ensure_root_table(i, Prot::DATA)
}

/// One `translate`, same reason.
fn probe(be: &mut Mem, root: u64, va: u64) -> Option<Map> {
    Mapper::new(be, root, false).translate(va)
}

/// A frame source over the suite's one pool, for changing the machine's own
/// tables: the engine's allocator seen as a `Backend`. `Mapper` checks every
/// frame it walks into, so a frame from somewhere else cannot be written through.
struct Machine;

impl Backend for Machine {
    fn take(&mut self) -> Option<u64> {
        take_frame()
    }
    fn give(&mut self, frame: u64) {
        give_frame(frame)
    }
    fn page(&self, frame: u64) -> *mut u64 {
        page_of(frame)
    }
}

/// One entry of a table the suite's `Mem` owns, read back without the mapper.
fn word(be: &Mem, frame: u64, at: usize) -> u64 {
    unsafe { *be.page(frame).add(at) }
}

/// One directory entry naming a table, in the shape `task.rs::leaf` writes.
fn dir_entry(child: u64) -> u64 {
    child | paging::PRESENT | paging::WRITABLE | paging::USER
}

/// One page-table entry naming a frame: present, user, writable, not large.
fn leaf(frame: u64) -> u64 {
    frame | paging::PRESENT | paging::WRITABLE | paging::USER
}

#[test]
fn the_app_window_must_start_on_a_root_entry() {
    let _p = Pge::locked();
    // One root entry spans ENTRIES gigabytes, so the base must be on that stride.
    assert_eq!(paging::dir_slot(WINDOW_BASE, GIB, WINDOW_SLOTS), Some(1));
    assert_eq!(paging::dir_slot(0, GIB, WINDOW_SLOTS), Some(0), "arithmetically legal; the kernel still keeps page 0 empty");
    assert_eq!(paging::dir_slot(255 * (ENTRIES as u64 * GIB), GIB, WINDOW_SLOTS), Some(255), "the last window below the hole");
    // The Pi's base, and any other 1 GiB start: half-way into root slot 0, so
    // the walk would read directory entry 256 where the writer wrote entry 0,
    // and an app page would fault forever on a mapping plainly in the table.
    assert_eq!(paging::dir_slot(1 << 38, GIB, WINDOW_SLOTS), None, "2^38 is not a whole root entry");
    assert_eq!(paging::dir_slot(1 << 30, GIB, WINDOW_SLOTS), None, "nor is 1 GiB");
    assert_eq!(paging::dir_slot(3 * (1 << 38), GIB, WINDOW_SLOTS), None, "nor 1.5 root entries");
    // Sizes that cannot fit one directory page, or one address space.
    assert_eq!(paging::dir_slot(WINDOW_BASE, GIB, ENTRIES + 1), None, "one page of entries is the limit");
    assert_eq!(paging::dir_slot(WINDOW_BASE, GIB, 0), None, "an empty window names nothing");
    assert_eq!(paging::dir_slot(WINDOW_BASE, 0, WINDOW_SLOTS), None, "a zero-size slot has no index");
    assert_eq!(paging::dir_slot(1 << 47, GIB, WINDOW_SLOTS), None, "the non-canonical hole is not a window");
    // The top of the address space, aligned to a root entry: 256 slots still
    // fit inside it, 512 do not.
    let top = !(ENTRIES as u64 * GIB - 1);
    assert_eq!(paging::dir_slot(top, GIB, WINDOW_SLOTS), Some((1 << 25) - 1), "a kernel-half window that does fit");
    assert_eq!(paging::dir_slot(top, GIB, ENTRIES), None, "a window that runs off the top of the address space");
}

#[test]
fn every_directory_slot_number_is_the_walk_index() {
    let _p = Pge::locked();
    // Root slot 1, directory entries 0..256: each slot leads down to one 4 KiB
    // leaf with a frame of its own, so a translation names which slot was read.
    // The leaf frames sit above every frame the fake memory hands out, so no
    // leaf can be mistaken for one of the tables.
    let mut be = Mem::new(2 * WINDOW_SLOTS + 8);
    let root = be.take().unwrap();
    let dir = be.take().unwrap();
    let first = 0x4_0000_0000u64;
    put(&be, root, 1, dir_entry(dir));
    for k in 0..WINDOW_SLOTS {
        let (pd, pt) = (be.take().unwrap(), be.take().unwrap());
        put(&be, pd, 0, dir_entry(pt));
        put(&be, pt, 0, leaf(first + (k as u64) * paging::PAGE));
        put(&be, dir, k, dir_entry(pd));
    }
    let m = Mapper::new(&mut be, root, false);
    for k in 0..WINDOW_SLOTS {
        let va = WINDOW_BASE + (k as u64) * GIB;
        let t = m.translate(va).unwrap_or_else(|| panic!("slot {k} at {va:#x} does not resolve"));
        assert_eq!(t.size, Size::K4);
        assert_eq!(t.frame, first + (k as u64) * paging::PAGE, "slot {k} resolved to another slot's leaf");
    }
    // The window ends where the shared layer says it does: the top half of the
    // directory page is free, so nothing lives above the last slot.
    assert_eq!(m.translate(WINDOW_BASE + (WINDOW_SLOTS as u64) * GIB), None, "slot 256 is empty by the window's end");
    assert_eq!(m.translate(WINDOW_BASE - GIB), None, "the root slot holds nothing below the window");
    assert_eq!(m.translate(0), None, "and nothing at the bottom of the address space");
}

#[test]
fn a_window_between_root_slots_maps_the_wrong_addresses() {
    // The negative control for the same tables hung at the Pi's base: the
    // leaf written for slot k is reachable 256 GiB low, and the address the
    // shared layer believes it mapped resolves to nothing. This is why the
    // Intel window moved, not a preference about load addresses.
    let mut be = Mem::new(2 * WINDOW_SLOTS + 8);
    let root = be.take().unwrap();
    let dir = be.take().unwrap();
    let first = 0x4_0000_0000u64;
    put(&be, root, 0, dir_entry(dir));
    for k in 0..WINDOW_SLOTS {
        let (pd, pt) = (be.take().unwrap(), be.take().unwrap());
        put(&be, pd, 0, dir_entry(pt));
        put(&be, pt, 0, leaf(first + (k as u64) * paging::PAGE));
        put(&be, dir, k, dir_entry(pd));
    }
    let m = Mapper::new(&mut be, root, false);
    let want = 1u64 << 38;
    assert_eq!(m.translate(want), None, "the first app address of a 2^38 window has no entry");
    assert_eq!(m.translate(want + GIB), None, "nor the second");
    assert_eq!(m.translate(want + (WINDOW_SLOTS as u64 - 1) * GIB), None, "nor the last");
    let t = m.translate(0).expect("the leaf the writer meant for slot 0 lands at 0");
    assert_eq!(t.frame, first, "one root entry below where it belongs");
    let t = m.translate(7 * GIB).expect("and the same for slot 7");
    assert_eq!(t.frame, first + 7 * paging::PAGE);
}

// The context engine: per-core ids, the generation check, shootdowns and the
// quarantine. Everything here runs against one machine: a frame pool over one
// leaked buffer, a stand-in boot table, and a log in place of an interrupt
// controller. The engine keeps one row per core and the suite shares the eight
// of them, so every test takes the one mutex (`Pge::locked`, or `Engine::on`,
// which takes it and then puts the engine back the way a cold boot left it). The
// mutex is what makes a run safe, and the reset is what makes it the same run
// whoever finished first: the default parallel runner passes, and so does
// `--test-threads 1`. Without the reset half of these assertions were true only
// in the order the tests are written down in, which is how two of them went
// intermittently red on 14 Dec.

use super::paging::ctx::{self, Config, Hooks, Path, PCID_FIRST, PCID_KERNEL, PCID_LAST};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

static CTX_LOCK: Mutex<()> = Mutex::new(());
static CTX_FREE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static IPI: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// Where the one buffer of fake memory starts. Frames are addresses inside it,
/// because that is what the real machine calls a frame.
static BASE: OnceLock<u64> = OnceLock::new();
static BOOT: AtomicU64 = AtomicU64::new(0);
const POOL_FRAMES: usize = 4096;

/// The address of the frame `off` bytes into the pool.
fn addr(off: u64) -> u64 {
    *BASE.get().unwrap() + off
}

/// The shared layer asks the arch for a pointer to a page, and gets null when
/// the frame is not one it can reach. Here the reachable frames are the ones
/// inside the pool, page-aligned like the real thing.
fn page_of(frame: u64) -> *mut u64 {
    let base = *BASE.get().unwrap_or(&1);
    if frame < base || !(frame - base).is_multiple_of(paging::PAGE) {
        return core::ptr::null_mut();
    }
    if ((frame - base) / paging::PAGE) as usize >= POOL_FRAMES {
        return core::ptr::null_mut();
    }
    frame as *mut u64
}

fn words_at(a: u64) -> &'static mut [u64] {
    unsafe { core::slice::from_raw_parts_mut(a as *mut u64, ENTRIES) }
}

/// A frame by the number the engine knows it by, which is its address.
fn frame_words(a: u64) -> &'static mut [u64] {
    assert!(!page_of(a).is_null(), "frame {:x} is not in the pool", a);
    words_at(a)
}

/// When non-zero, the next frame the engine is given comes back this many bytes
/// off its page boundary, and the real frame is remembered in [`SPOOF_ORIGIN`]
/// so the test can put it back. This is how the tests feed the engine a table
/// that no allocator on earth should hand it - the shape a `Box<[u64; 512]>`
/// has, eight-byte aligned and nothing more.
static TAKE_SPOOF: AtomicU64 = AtomicU64::new(0);
static SPOOF_ORIGIN: AtomicU64 = AtomicU64::new(0);
/// Frames the engine gave back that the pool cannot hold. One of these after a
/// spoofed take is the proof that the engine refused the frame and returned it.
static SPOOF_DROPPED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn take_frame() -> Option<u64> {
    let real = CTX_FREE.lock().unwrap_or_else(|e| e.into_inner()).pop()?;
    let off = TAKE_SPOOF.load(Ordering::Relaxed);
    if off == 0 {
        return Some(real);
    }
    TAKE_SPOOF.store(0, Ordering::Relaxed);
    SPOOF_ORIGIN.store(real, Ordering::Relaxed);
    Some(real + off)
}

/// A directory whose holders are read while the engine gives a frame back, and
/// what `held_by` said then (all ones until a frame comes back).
static WATCH_DIR: AtomicU64 = AtomicU64::new(0);
static WATCH_HELD: AtomicU64 = AtomicU64::new(!0);

fn give_frame(f: u64) {
    let watched = WATCH_DIR.load(Ordering::Relaxed);
    if watched != 0 {
        WATCH_HELD.store(ctx::held_by(watched), Ordering::Relaxed);
    }
    // A frame the pool does not own is not a frame: pushing it would hand out
    // somebody else's page later, so it is dropped and counted instead.
    if page_of(f).is_null() {
        SPOOF_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    CTX_FREE.lock().unwrap_or_else(|e| e.into_inner()).push(f);
}

/// Put the frame a spoof took out of the pool back into it.
fn unspoof() {
    let real = SPOOF_ORIGIN.swap(0, Ordering::Relaxed);
    if real != 0 {
        CTX_FREE.lock().unwrap_or_else(|e| e.into_inner()).push(real);
    }
}

fn pool_frames() -> usize {
    CTX_FREE.lock().unwrap_or_else(|e| e.into_inner()).len()
}

fn kernel_cr3() -> u64 {
    BOOT.load(Ordering::Relaxed)
}

fn note_ipi(mask: u64) {
    IPI.lock().unwrap_or_else(|e| e.into_inner()).push(mask);
}

fn clear_ipis() {
    ipi_log().clear();
}

fn ipi_log() -> Vec<u64> {
    let mut g = IPI.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *g)
}

static HOOKS: Hooks = Hooks {
    take: take_frame,
    give: give_frame,
    page_of,
    kernel_cr3,
    ipi: note_ipi,
};

/// The window `mmu.rs` uses, as the real thing has it: the task directory hangs
/// from root entry 255 (the last one under the canonical hole, because QEMU's
/// 64-bit PCI window lives at 2^39), and the engine borrows the three entries
/// at the top of the directory page. One root entry spans 512 GiB, and the
/// window is 256 GiB of one-gigabyte slots, so entries 256.. of the directory
/// are the shared layer's to ignore and ours to write.
static CFG: Config = Config {
    hooks: &HOOKS,
    root_slot: 255,
    gen_at: 256,
    token_at: 257,
    root_at: 258,
    invpcid: false,
};

/// One machine for the whole suite: the buffer, the free list, and a boot table
/// with three kernel-half entries and nothing else. Global pages are on, as
/// they are on every core that reaches this code.
static MACHINE: Once = Once::new();

fn machine() {
    MACHINE.call_once(|| {
        // Over-allocated by a page and cut to an alignment, so a frame number
        // divides the way a physical address does.
        let buf = Box::leak(vec![0u8; (POOL_FRAMES + 1) * paging::PAGE as usize].into_boxed_slice());
        let raw = buf.as_mut_ptr() as u64;
        let base = (raw + paging::PAGE - 1) & !(paging::PAGE - 1);
        BASE.set(base).expect("one pool for the suite");
        let boot = addr((POOL_FRAMES as u64 - 1) * paging::PAGE);
        BOOT.store(boot, Ordering::Relaxed);
        seed_boot(words_at(boot));
        // The boot table is the last frame and never comes around; frame 1 is
        // kept out too, so nothing can mistake a null-looking address for one.
        *CTX_FREE.lock().unwrap_or_else(|e| e.into_inner()) =
            (2..POOL_FRAMES as u64 - 1).rev().map(|f| addr(f * paging::PAGE)).collect();
    });
    // Every core claims its row when it starts using its own root table, which
    // is `boot_contexts` on the machine; the suite does all eight up front.
    for core in 0..ctx::MAX_CORES {
        ctx::init(&CFG, core, true);
    }
}


/// Turn CR4.PGE to what one test needs, holding the suite lock while it is
/// there: the bit is a machine-wide one, `Prot::entry` reads it, and other
/// tests assert what the entry looks like with the bit clear.
struct Pge(Option<MutexGuard<'static, ()>>, bool);

impl Pge {
    fn set(on: bool) -> Pge {
        let g = CTX_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let was = paging::global_pages_enabled();
        paging::cr4_pge_changed(on);
        Pge(Some(g), was)
    }

    /// The suite lock, and CR4.PGE left exactly as it was, for a test that shares
    /// the machine's counters or its allocator but never looks at a context.
    fn locked() -> Pge {
        Pge::set(paging::global_pages_enabled())
    }
}

impl Drop for Pge {
    fn drop(&mut self) {
        paging::cr4_pge_changed(self.1);
    }
}

/// The machine's one boot table as the boot builder left it: the image, the heap
/// and the RAM in slot 0, the 64-bit BARs in slot 1, the negative half starting at
/// 256, and nothing else. `machine()` lays this down once; every engine test gets
/// it back, because a test that put a table in a root slot and failed on the way
/// out would otherwise hand the next one a kernel half already claimed.
fn seed_boot(words: &mut [u64]) {
    words.fill(0);
    words[paging::KERNEL_FIRST] = 0x1000 | paging::PRESENT | paging::WRITABLE;
    words[paging::KERNEL_FIRST + 1] = 0x20_0000 | paging::PRESENT | paging::WRITABLE;
    words[ENTRIES - 1] = 0x30_0000 | paging::PRESENT | paging::WRITABLE | paging::NX;
}

/// One engine test, guard to release: the suite lock, the one machine, the engine
/// as a cold boot leaves it, and the boot table as `machine()` laid it down.
///
/// The lock is what makes the default parallel runner safe. The engine is one set
/// of rows, one root ring, one quarantine and one boot table for the whole suite,
/// so a test that counts frames cannot count them while another is spending them,
/// and CR4.PGE is a machine-wide bit that `Pge` alone serialises.
///
/// The reset is what makes the answer not depend on which test happened to run
/// last. Half of these assert on an absolute count - `quarantined() == 2`, one id
/// held, the pool back on the frame it started on, the kernel half still open or
/// already shut - and under `--test-threads 1` those counts came right out of the
/// order the tests are written in, which the parallel runner does not honour.
struct Engine(Pge);

impl Engine {
    /// Global pages on, as they are on every core that reaches this code, and as
    /// the one test that means to run without them turns off again itself.
    fn on() -> Engine {
        let p = Pge::set(true);
        machine();
        ctx::reset(true);
        seed_boot(words_at(kernel_cr3()));
        crate::entry::KERNEL_CR3.store(0, Ordering::Relaxed);
        Engine(p)
    }
}

/// A fresh directory page: zeroed, with one 1 GiB slot pointing at a table that
/// holds one 4 KiB leaf, so the window is real and the frames are honest.
fn new_dir(slot: usize, frame: u64) -> u64 {
    let dir = take_frame().expect("a directory page");
    frame_words(dir).fill(0);
    let pd = take_frame().expect("a page-directory table");
    frame_words(pd).fill(0);
    let pt = take_frame().expect("a page table");
    frame_words(pt).fill(0);
    frame_words(pt)[9] = leaf(frame);
    frame_words(pd)[7] = dir_entry(pt);
    frame_words(dir)[slot] = dir_entry(pd);
    dir
}

fn root_of_dir(dir: u64) -> u64 {
    words_at(dir)[CFG.root_at] & paging::FRAME
}

fn rev_of_dir(dir: u64) -> u64 {
    words_at(dir)[CFG.gen_at]
}

#[test]
fn a_warm_context_is_loaded_keeping_its_translations() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let cold = ctx::switch(1, dir);
    assert!(cold.built && cold.flush && !cold.hit, "the first sight of a program builds and flushes");
    assert!(cold.pcid >= PCID_FIRST && cold.pcid <= PCID_LAST, "an id out of the ring, whatever the core took before");
    assert_eq!(cold.cr3 & paging::CR3_NO_FLUSH, 0, "a cold load asks for the flush");
    assert_eq!(cold.cr3 & paging::PCID_MASK, cold.pcid as u64, "and carries it");
    assert_eq!(cold.cr3 & paging::FRAME, root_of_dir(dir), "the root the page names is the one loaded");

    let warm = ctx::switch(1, dir);
    assert!(warm.hit && !warm.flush && !warm.built, "a warm switch is a CR3 write and nothing else");
    assert_eq!(warm.cr3 & paging::CR3_NO_FLUSH, paging::CR3_NO_FLUSH, "bit 63 set: keep what this core has");
    assert_eq!(warm.pcid, cold.pcid, "the same program, the same id");

    let root = frame_words(root_of_dir(dir));
    assert_eq!(root[CFG.root_slot], dir | paging::PRESENT | paging::WRITABLE | paging::USER, "the window hangs from the one slot the base names");
    assert!(root[..CFG.root_slot].iter().all(|&e| e == 0) && root[CFG.root_slot + 1..paging::KERNEL_FIRST].iter().all(|&e| e == 0), "nothing else in the user half");
    let boot = frame_words(kernel_cr3());
    for i in paging::KERNEL_FIRST..ENTRIES {
        assert_eq!(
            root[i] & !paging::GLOBAL,
            boot[i] & !paging::GLOBAL,
            "root entry {i} differs from the boot table"
        );
        if boot[i] & paging::PRESENT != 0 {
            assert_ne!(root[i] & paging::GLOBAL, 0, "the kernel half is global while the cores honour the bit");
        }
    }
    ctx::retire(1, dir);
}

#[test]
fn two_programs_share_the_kernel_half_and_not_the_user_half() {
    let _e = Engine::on();
    let a = new_dir(0, 0x4_0000_0000);
    let b = new_dir(3, 0x5_0000_0000);
    let da = ctx::switch(2, a);
    let db = ctx::switch(2, b);
    assert!(da.built && db.built);
    assert_ne!(da.pcid, db.pcid, "one id per program per core");
    assert_ne!(da.cr3 & paging::FRAME, db.cr3 & paging::FRAME, "and one root table per program");
    let (ra, rb) = (frame_words(da.cr3 & paging::FRAME), frame_words(db.cr3 & paging::FRAME));
    assert_eq!(&ra[paging::KERNEL_FIRST..], &rb[paging::KERNEL_FIRST..], "the kernel half is identical in every root");
    assert_ne!(ra[CFG.root_slot], rb[CFG.root_slot], "the user halves are not");
    assert_eq!(ctx::generation(a), 0, "a program that has not had anything taken out of it");
    ctx::retire(2, a);
    ctx::retire(2, b);
}

#[test]
fn the_global_bit_follows_the_core_that_honours_it() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let d = ctx::switch(3, dir);
    let root = frame_words(d.cr3 & paging::FRAME);
    assert_ne!(root[paging::KERNEL_FIRST] & paging::GLOBAL, 0, "with CR4.PGE on, the bit is on");
    ctx::retire(3, dir);
    paging::cr4_pge_changed(false);
    let dir2 = new_dir(0, 0x4_0000_0000);
    let d2 = ctx::switch(3, dir2);
    let root2 = frame_words(d2.cr3 & paging::FRAME);
    assert_eq!(root2[paging::KERNEL_FIRST] & paging::GLOBAL, 0, "with it off, an entry that looked global would lie");
    assert_eq!(root2[paging::KERNEL_FIRST] & !paging::GLOBAL, frame_words(kernel_cr3())[paging::KERNEL_FIRST]);
    ctx::retire(3, dir2);
}

#[test]
fn without_context_ids_the_switch_is_a_write_that_flushes() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::init(&CFG, 4, false);
    assert_eq!(ctx::path_of(4), Path::Untagged);
    let d = ctx::switch(4, dir);
    assert!(d.built && d.flush && !d.hit);
    assert_eq!(d.cr3 & paging::PCID_MASK, 0, "no id to tag the write with");
    assert_eq!(d.pcid, 0);
    // Every switch on this core flushes, warm or not: that is the fallback, and
    // it is why the kernel half is global rather than copied per program.
    let built = ctx::stats(4).builds;
    let again = ctx::switch(4, dir);
    assert!(again.hit && again.flush && !again.built, "the root is kept, the translations are not");
    assert_eq!(again.cr3, d.cr3, "the same table, untagged");
    assert_eq!(again.cr3 & paging::CR3_NO_FLUSH, 0, "and still no bit 63 on a warm hit, which is reserved while PCIDE is clear");
    assert_eq!(ctx::stats(4).builds, built, "the first switch built the root and the second hit it; the counter is per core and cumulative, so the check is a difference");
    ctx::retire(4, dir);
    ctx::init(&CFG, 4, true);
}

#[test]
fn a_removal_flushes_here_and_tells_the_cores_running_it() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let va = WINDOW_BASE + 7 * GIB + 9 * paging::PAGE;
    let me = ctx::switch(5, dir);
    let other = ctx::switch(6, dir);
    assert_eq!(me.cr3 & paging::FRAME, other.cr3 & paging::FRAME, "one root for one address space, whatever the id");
    assert!(other.pcid >= PCID_FIRST && other.pcid <= PCID_LAST, "ids are per-core, so two cores may hold the same number");
    assert_eq!(ctx::mask_running(dir), (1 << 5) | (1 << 6));

    clear_ipis();
    let flushed = ctx::stats(5).flush_pages;
    let (seq, mask) = ctx::unmap(5, va, va + paging::PAGE);
    assert_ne!(seq, 0, "another core was running it, so the frames need a witness");
    assert_eq!(mask, 1 << 6, "and it says who");
    assert_eq!(*ipi_log(), vec![1 << 6], "one interrupt, to the core that needed it");
    assert_eq!(ctx::stats(5).flush_pages - flushed, 1, "the range was one page");
    assert_eq!(ctx::generation(dir), 2, "the directory says it changed");
    assert_eq!(rev_of_dir(dir), 2);

    let back = ctx::switch(5, dir);
    assert!(back.hit && !back.flush, "the core that did the removal knows its own TLB is clean");
    assert_eq!(ctx::on_shootdown(6), 1, "the other core answers");
    let answered = ctx::switch(6, dir);
    assert!(answered.hit && !answered.flush, "and does not pay a second time for the same removal");
    ctx::retire(5, dir);
    ctx::retire(6, dir);
}

#[test]
fn a_core_that_never_answered_pays_one_flush_when_it_comes_back() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let va = WINDOW_BASE + 3 * GIB + 9 * paging::PAGE;
    ctx::switch(3, dir);
    ctx::switch(4, dir);
    clear_ipis();
    let (seq, mask) = ctx::unmap(3, va, va + paging::PAGE);
    assert_ne!(seq, 0);
    assert_eq!(mask, 1 << 4);
    let late = ctx::switch(4, dir);
    assert!(!late.hit && !late.built, "the root is still the right table, the translations are not");
    assert!(late.flush, "so the load asks for the flush as it goes");
    assert_eq!(late.cr3 & paging::CR3_NO_FLUSH, 0);
    assert_ne!(late.pcid, 0, "and a fresh id, since the old one may still hold the removal");
    assert_eq!(late.cr3 & paging::FRAME, root_of_dir(dir), "one root per address space");
    ctx::retire(3, dir);
    ctx::retire(4, dir);
}

#[test]
fn a_long_removal_is_one_context_flush_not_a_thousand_invlpgs() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(1, dir);
    let (pages, full) = (ctx::stats(1).flush_pages, ctx::stats(1).flush_full);
    assert_eq!(ctx::unmap(1, WINDOW_BASE, WINDOW_BASE + 4096 * paging::PAGE), (0, 0), "nobody else was running it");
    assert_eq!(ctx::stats(1).flush_pages, pages, "4096 pages is past the threshold");
    assert_eq!(ctx::stats(1).flush_full, full + 1);
    assert_eq!(ctx::generation(dir), 2, "and the generation moved all the same");
    ctx::retire(1, dir);
}

#[test]
fn frames_wait_for_the_answer_that_names_them() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let va = WINDOW_BASE + GIB + 9 * paging::PAGE;
    ctx::switch(0, dir);
    ctx::switch(2, dir);
    let (f1, f2) = (take_frame().unwrap(), take_frame().unwrap());
    clear_ipis();
    let (seq, _) = ctx::unmap(0, va, va + paging::PAGE);
    assert!(!ctx::hold(0, 0, 1 << 2, &[f1]), "a removal with nobody to tell needs no witness");
    assert!(!ctx::hold(0, seq, 0, &[f1]), "nor does an empty mask");
    assert!(ctx::hold(0, seq, 1 << 2, &[f1, f2]));
    assert_eq!(ctx::quarantined(), 2);
    assert_eq!(ctx::drain(|_| panic!("core 2 has not answered")), 0);
    assert_eq!(ctx::on_shootdown(2), 1);
    let mut freed = Vec::new();
    assert_eq!(ctx::drain(|f| { freed.push(f); give_frame(f); }), 2);
    freed.sort();
    assert_eq!(freed, vec![f1.min(f2), f1.max(f2)], "both frames came back");
    assert_eq!(ctx::quarantined(), 0);
    ctx::retire(0, dir);
    ctx::retire(2, dir);
}

/// The waiting policy itself, at the size a suite can reach without filling eight
/// batches: a chunk is split by `DEFER_FRAMES`, everything the quarantine has room
/// for is held, and a call with nothing to key on frees nothing and defers nothing
/// (its caller frees the frames itself, which is `mmu::reclaim`'s first branch). The
/// exhaustion paths below it - quarantine full, deferred list full, frames lost -
/// need a machine whose batches are small, which is the next thing this crate needs.
#[test]
fn hold_or_defer_holds_by_the_chunk_and_keys_by_the_removal() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(5, dir);
    ctx::switch(6, dir);
    let frames: Vec<u64> = (0..ctx::DEFER_FRAMES + 8).map(|_| take_frame().expect("a pool frame")).collect();
    // Nothing announced, so nothing to witness: the engine takes none of it.
    let mut freed = Vec::new();
    let out = ctx::hold_or_defer(5, 0, 1 << 6, &frames[..4], |f| {
        freed.push(f);
        give_frame(f);
    });
    assert_eq!(out, ctx::Outcome::default(), "a removal nobody was told about is not the engine's to hold");
    assert!(freed.is_empty(), "and it frees nothing either: that is the caller's job");
    let (seq, mask) = ctx::unmap(5, WINDOW_BASE + GIB + 12 * paging::PAGE, WINDOW_BASE + GIB + 13 * paging::PAGE);
    assert_ne!((seq, mask), (0, 0), "core 6 is running it");
    assert_eq!(ctx::quarantined(), 0, "an unmap alone holds no frames");
    let out = ctx::hold_or_defer(5, seq, mask, &frames, |f| {
        freed.push(f);
        give_frame(f);
    });
    assert_eq!((out.held, out.deferred, out.lost), (frames.len(), 0, 0), "one batch short of two: split, and both fit");
    assert_eq!(ctx::quarantined(), frames.len(), "all of it held, none of it freed");
    assert!(freed.is_empty(), "core 6 has not answered");
    assert!(ctx::on_shootdown(6) > 0, "and now it has");
    // One frame, held and freed inside the same call: the answer had already arrived,
    // and the drain that follows every chunk is what makes that the common case. A
    // different frame each call, because the suite's pool would notice a double give.
    let out2 = ctx::hold_or_defer(5, seq, mask, &frames[..1], |f| {
        freed.push(f);
        give_frame(f);
    });
    assert_eq!((out2.held, out2.deferred, out2.lost), (1, 0, 0), "one more, in a batch of its own");
    assert_eq!(freed.len(), frames.len() + 1, "the answer freed the chunk, and the drain freed the frame");
    assert_eq!(ctx::quarantined(), 0, "nothing is left held");
    let out3 = ctx::hold_or_defer(5, seq, mask, &frames[1..2], |f| {
        freed.push(f);
        give_frame(f);
    });
    assert_eq!((out3.held, freed.len()), (1, frames.len() + 2), "same again, one frame at a time");
    assert_eq!(ctx::deferred(), 0, "and at this size nothing ever reached the deferred list");
    ctx::retire(5, dir);
    ctx::retire(6, dir);
}

#[test]
fn a_full_box_is_answered_with_one_context_flush() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(6, dir);
    ctx::switch(7, dir);
    let (pages, full) = (ctx::stats(7).flush_pages, ctx::stats(7).flush_full);
    for k in 0..6 {
        let va = WINDOW_BASE + 5 * GIB + k * paging::PAGE;
        assert_ne!(ctx::unmap(6, va, va + paging::PAGE).0, 0);
    }
    assert_eq!(ctx::on_shootdown(7), 4, "the box held four, and said so about the rest");
    assert_eq!(ctx::stats(7).flush_full, full + 1, "so one write to CR3 covers the lot");
    assert_eq!(ctx::stats(7).flush_pages, pages);
    ctx::retire(6, dir);
    ctx::retire(7, dir);
}

#[test]
fn a_retired_space_frees_its_root_and_a_reborn_page_cannot_run_on_it() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let root = ctx::switch(7, dir).cr3 & paging::FRAME;
    assert_ne!(root, 0);
    let free = pool_frames() + ctx::parked();
    let token = words_at(dir)[CFG.token_at];
    assert_ne!(token & !1, 0, "claimed");
    ctx::retire(7, dir);
    // The root goes to the ring. The window tables the directory names are the
    // task layer's (`Space::tables`), freed by its own drop, never here.
    assert_eq!(pool_frames() + ctx::parked(), free + 1, "the root table came back, into the ring or the pool, and nothing else");
    assert_eq!(root_of_dir(dir), 0, "and the page no longer names one");
    assert_eq!(words_at(dir)[CFG.token_at] & !1, 0, "no token, so no cache entry can hit on it");
    assert_eq!(ctx::current(7), 0, "the core stopped answering for it");

    // The same page, handed back to a new address space after being zeroed, as
    // the layer does: the old entry cannot be reloaded, and the new owner gets
    // a table of its own built from scratch. The frame underneath may well be
    // the one that was just freed - that is the point of a pool - so what has
    // to differ is the token, which is what every cache entry is keyed on.
    // The page comes back from the pool, zeroed, and is handed to a new program
    // that happens to get the same physical page.
    words_at(dir).fill(0);
    words_at(dir)[0] = dir_entry(0x9_0000);
    let d2 = ctx::switch(7, dir);
    assert!(d2.built && d2.flush && !d2.hit, "a reborn directory is a new program");
    assert_ne!(d2.cr3, 0, "the reborn directory got a root table: token {:x} root-word {:x} frames {}", words_at(dir)[CFG.token_at], words_at(dir)[CFG.root_at], pool_frames());
    assert_ne!(words_at(dir)[CFG.token_at], token, "a new birth token, so no old entry can hit");
    assert_eq!(words_at(d2.cr3 & paging::FRAME)[CFG.root_slot], dir | paging::PRESENT | paging::WRITABLE | paging::USER);
    ctx::retire(7, dir);
}

#[test]
fn the_id_ring_wraps_without_burning_anything() {
    let _e = Engine::on();
    // Twelve programs on one core with a cache of eight: every load is cold,
    // which is how a real core spends its ids, and the ring has to wrap inside
    // the run without ever handing one id to two live contexts.
    let dirs: Vec<u64> = (0..12u64).map(|k| new_dir(0, 0x4_0000_0000 + k * paging::PAGE)).collect();
    let roots: Vec<u64> = dirs.iter().map(|&d| ctx::switch(5, d).cr3 & paging::FRAME).collect();
    assert!(roots.iter().all(|&r| r != 0) && roots.windows(2).all(|w| w[0] != w[1]), "a root table each");
    let mut ids = Vec::new();
    let mut cold = 0u64;
    let recycled = ctx::stats(5).recycled;
    for round in 0..400 {
        for (k, &d) in dirs.iter().enumerate() {
            let x = ctx::switch(5, d);
            assert!(x.pcid >= PCID_FIRST && x.pcid <= PCID_LAST, "an id out of the ring: {:x}", x.pcid);
            assert_ne!(x.pcid, PCID_KERNEL, "an id of its own, never the kernel's");
            if !x.hit {
                assert_eq!(x.cr3 & paging::CR3_NO_FLUSH, 0, "a cold context asks for its own flush: {:?}", x);
                cold += 1;
            } else {
                assert_eq!(x.cr3 & paging::CR3_NO_FLUSH, paging::CR3_NO_FLUSH, "a warm one keeps what it had: {:?}", x);
            }
            assert!(!x.built, "cold but never rebuilt: round {round}, program {k}");
            assert_eq!(x.cr3 & paging::FRAME, roots[k], "one root table per program, four thousand cold loads");
            let held = ctx::held_ids(5);
            let live = held.iter().filter(|&&i| i != 0).copied().collect::<std::collections::HashSet<_>>();
            assert_eq!(live.len(), held.iter().filter(|&&i| i != 0).count(), "one id, one context on a core: {held:?}");
            ids.push(x.pcid);
        }
    }
    // Twelve programs, eight slots: nearly every load is cold, so the run spends
    // well over the 4093 ids the ring holds and must wrap more than once.
    assert!(cold > 4500, "twelve programs, eight slots: {cold} of {} loads were cold", ids.len());
    assert!(
        ctx::stats(5).recycled >= recycled + cold / (PCID_LAST - PCID_FIRST + 1) as u64,
        "{} cold loads, {} wraps reported",
        cold,
        ctx::stats(5).recycled - recycled
    );
    assert!(ctx::stats(5).recycled > recycled, "and said so");
    for &d in dirs.iter() {
        ctx::retire(5, d);
    }
}

#[test]
fn roots_come_back_rather_than_leak() {
    let _e = Engine::on();
    let free = pool_frames() + ctx::parked();
    for k in 0..200u64 {
        let dir = new_dir((k as usize) % 4, 0x4_0000_0000 + k * paging::PAGE);
        let d = ctx::switch((k as usize) % MAX_CORES_TEST, dir);
        assert_ne!(d.cr3, 0, "program {k} got a root");
        ctx::retire((k as usize) % MAX_CORES_TEST, dir);
    }
    // The directory page and its two window tables are the test's, standing in for
    // the task layer, and stay its; the root the engine built comes back every time,
    // so two hundred programs cost exactly the six hundred caller-owned pages and no
    // root is left in a row, a ring or the allocator's bad debt. Nothing is evicted
    // here - each core retires its program before the next - which is what makes the
    // number exact rather than a residue of the test that ran before this one.
    assert_eq!(pool_frames() + ctx::parked(), free - 600, "two hundred programs, two hundred roots back, six hundred pages of the caller's gone");
}

const MAX_CORES_TEST: usize = 4;

#[test]
fn a_new_kernel_root_entry_after_a_clone_is_refused() {
    let _e = Engine::on();
    // The rule only bites once a program has cloned the kernel half, so this test
    // closes it rather than trusting which test ran before it.
    let seeded = new_dir(0, 0x4_0000_0000);
    assert_ne!(ctx::switch(4, seeded).cr3, 0, "a program is running");
    assert!(ctx::kernel_half_is_closed(), "a program has cloned the kernel half");
    let mut be = Mem::new(64);
    let root = be.take().unwrap();
    let mut m0 = Mapper::new(&mut be, root, false);
    m0.zero_table(root);
    put(&be, root, paging::KERNEL_FIRST, 0x1000 | paging::PRESENT | paging::WRITABLE);
    {
        // Below an entry that is there: legal, and the programs that copied the
        // kernel half see it because the table it names is shared.
        let mut m = Mapper::new(&mut be, root, false).boot_root();
        m.map_4k(paging::KERNEL_NEGATIVE_FIRST + 0x1000, 0x2000, Prot::DATA).unwrap();
        assert_eq!(m.translate(paging::KERNEL_NEGATIVE_FIRST + 0x1000).unwrap().frame, 0x2000);
    }
    let mut m = Mapper::new(&mut be, root, false).boot_root();
    // Root entry 300: the 44th of the negative half, one root entry spanning
    // 512 GiB. Empty, so mapping there would have to create it.
    let span = (paging::ENTRIES as u64) * paging::PAGE_1G;
    let va = paging::KERNEL_NEGATIVE_FIRST + 44 * span;
    assert_eq!(m.map_4k(va & !(paging::PAGE_1G - 1), 0x3000, Prot::DATA), Err(Error::Closed), "a kernel mapping no program would ever see");
    assert_eq!(m.translate(va), None, "and nothing was written while refusing it");
    // The same call on a mapper that never claimed to be the boot table is the
    // old behaviour, so the tests of the builder itself are untouched.
    let mut open = Mapper::new(&mut be, root, false);
    open.map_4k(va & !(paging::PAGE_1G - 1), 0x3000, Prot::DATA).unwrap();
    ctx::retire(4, seeded);
}

/// The kernel here is low-half: slot 0 is the image, the heap and the RAM, slot
/// 1 is where QEMU puts the 64-bit BARs (the xHCI window at 0xC0_0000_4000), and
/// the negative half starts at 256. Every program's root is a copy of this table,
/// so a boot-root mapper clears no top-level entry at all - any of those three
/// kinds of slot - and adds none once a program has cloned it. Growth *below* an
/// entry that is already there stays legal, because the table it names is shared
/// and every clone sees the new leaf.
#[test]
fn the_boot_table_refuses_to_take_the_kernel_half_away() {
    let _e = Engine::on();
    let seeded = new_dir(0, 0x4_0000_0000);
    ctx::init(&CFG, 3, true);
    ctx::switch(3, seeded);
    assert!(ctx::kernel_half_is_closed(), "a program has cloned the boot table once");

    let mut be = Mem::new(64);
    let root = be.take().unwrap();
    let mut m0 = Mapper::new(&mut be, root, false);
    m0.zero_table(root);
    // Taken from the same small allocator the mapper will build tables with, so
    // nothing here can collide with a frame the mapper hands itself - which is
    // what `Mem`'s free list does to a hardcoded 0x1000.
    let (low, bars, neg) = (be.take().unwrap(), be.take().unwrap(), be.take().unwrap());
    for (i, f) in [(0usize, low), (1, bars), (paging::KERNEL_FIRST, neg)] {
        put(&be, root, i, f | paging::PRESENT | paging::WRITABLE);
    }
    let slot = (paging::ENTRIES as u64) * paging::PAGE_1G;
    // One mapping per kind of slot, so there is something to take away.
    {
        let mut m = Mapper::new(&mut be, root, false).boot_root();
        m.map_4k(0x1000, 0x4000, Prot::DATA).unwrap();
        m.map_4k(0xC0_0000_4000, 0x5000, Prot::DEVICE).unwrap();
        m.map_4k(paging::KERNEL_NEGATIVE_FIRST + 0x1000, 0x6000, Prot::DATA).unwrap();
        assert_eq!(m.translate(0x1000).unwrap().frame, 0x4000, "below an entry that is already there is ordinary work");
        assert_eq!(m.translate(0xC0_0000_4000).unwrap().frame, 0x5000, "including a driver window in slot 1");
    }
    let mut m = Mapper::new(&mut be, root, false).boot_root();
    for (what, va) in [
        ("the image, the heap and the RAM", 0x1000u64),
        ("the BARs a driver is using", 0xC0_0000_4000),
        ("a negative-half mapping", paging::KERNEL_NEGATIVE_FIRST + 0x1000),
    ] {
        assert_eq!(m.unmap(va, paging::PAGE), Err(Error::Closed), "clearing {what} would leave every clone pointing at a free frame");
    }
    // A whole range is refused too, and a range that would only touch the window
    // slot - which the kernel must not occupy, and `build_root` checks.
    assert_eq!(m.unmap(0, paging::PAGE_1G), Err(Error::Closed), "a range that would clear slot 0");
    assert_eq!(m.unmap(CFG.root_slot as u64 * (paging::ENTRIES as u64 * paging::PAGE_1G), paging::PAGE), Err(Error::Closed), "the window's own slot is the engine's to clear");
    for (what, va) in [
        ("a fifth slot in the low half", 5 * slot),
        ("a slot above the BARs", 3 * slot),
        ("a new negative-half slot", paging::KERNEL_NEGATIVE_FIRST + 44 * slot),
    ] {
        assert_eq!(m.map_4k(va, 0x7000, Prot::DATA), Err(Error::Closed), "a new root entry is a kernel mapping {what} that no program has");
        assert_eq!(m.translate(va), None, "and refusing it wrote nothing");
    }
    // A mapper that never claimed to be the boot table keeps the old behaviour,
    // so the builder's own tests, which tear tables down, are untouched.
    let mut open = Mapper::new(&mut be, root, false);
    open.map_4k(44 * slot, 0x3000, Prot::DATA).unwrap();
    open.unmap(0x1000, paging::PAGE).unwrap();
    assert_eq!(open.translate(0x1000), None);
    ctx::retire(3, seeded);
}

/// A boot-table entry put back on unwind, so a test that writes into the
/// machine's one boot table cannot leave the next test with a taken root slot.
struct BootSlot(usize, u64);

impl BootSlot {
    fn set(index: usize, value: u64) -> Self {
        let words = frame_words(kernel_cr3());
        let old = words[index];
        words[index] = value;
        Self(index, old)
    }
}

impl Drop for BootSlot {
    fn drop(&mut self) {
        frame_words(kernel_cr3())[self.0] = self.1;
    }
}

/// A guard, so a failing assertion in this test does not hand the next test an
/// empty machine: the pool goes back the moment the test unwinds.
struct Drained(Option<Vec<u64>>);

impl Drop for Drained {
    fn drop(&mut self) {
        if let Some(frames) = self.0.take() {
            let mut free = CTX_FREE.lock().unwrap_or_else(|e| e.into_inner());
            free.extend(frames);
        }
    }
}

/// What `mmu::set_user_window` falls back to when the engine cannot give it a
/// context: a load of the kernel root, which must therefore need no page of its
/// own and must carry no id where no id is legal. A caller that ignores the
/// `false` and enters ring 3 anyway then finds an empty user half instead of
/// another program's memory, which is the whole point of the fallback.
#[test]
fn a_switch_that_cannot_get_a_page_still_has_the_kernel_to_step_onto() {
    let _e = Engine::on();
    ctx::init(&CFG, 5, true);
    ctx::init(&CFG, 7, false);
    // The engine keeps a ring of root tables of its own, so an empty allocator
    // is not enough to make a build fail: empty the ring first by giving it
    // somewhere to go, one cold switch each.
    let parked = ctx::parked();
    let dirs: Vec<u64> = (0..parked + 1).map(|i| new_dir(0, 0x4_0000_0000 + (i as u64) * paging::PAGE)).collect();
    for d in dirs[..parked].iter() {
        ctx::switch(5, *d);
    }
    assert_eq!(ctx::parked(), 0, "the parked tables went back to work");
    let drained = Drained(Some(
        CTX_FREE.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect(),
    ));
    assert_eq!(pool_frames(), 0, "and now the machine has no page at all");
    let last = dirs[parked];
    let was = ctx::current(5);
    assert_ne!(was, last, "core 5 is on some earlier directory");
    let cold = ctx::switch(5, last);
    assert_eq!(cold.cr3, 0, "no page, no root table, no context");
    assert_eq!(ctx::current(5), was, "and the row still names what it really runs, not the failure");
    let back = ctx::switch(5, 0);
    assert_ne!(back.cr3, 0, "the step back costs no page");
    assert_eq!(back.cr3 & paging::FRAME, kernel_cr3(), "onto the boot table");
    assert_eq!(back.pcid, paging::ctx::PCID_KERNEL, "under the kernel's own id");
    let untagged = ctx::switch(7, 0);
    assert_ne!(untagged.cr3, 0);
    assert_eq!(untagged.cr3 & paging::PCID_MASK, 0, "and no id in the bits a core without ids must find zero");
    drop(drained);
    let warm = ctx::switch(5, last);
    assert!(warm.built && !warm.hit, "the same directory loads as soon as a page is there");
    ctx::retire(5, last);
}

/// The engine takes its roots from the allocator and from its own ring, and it
/// must accept a frame as a page table only if the frame is on a page boundary:
/// a CR3 whose low bits are table bytes loads a table that is not there, the
/// fault comes back as an instruction fetch, and because it is the kernel that
/// is unmapped at that moment the machine triple-faults instead of reporting
/// anything. (Orchestrator, 14 Dec: a root from a plain 8-byte-aligned box did
/// exactly that on every boot that started a program.)
#[test]
fn a_root_that_is_not_on_a_page_boundary_is_refused() {
    let _e = Engine::on();
    ctx::init(&CFG, 5, true);
    let dir = new_dir(0, 0x4_0000_0000);
    let d = ctx::switch(5, dir);
    assert_ne!(d.cr3, 0, "with a normal machine the engine builds");
    let root = words_at(dir)[CFG.root_at];
    assert_eq!(root & 0xFFF, 0, "the root it built is a page and not an offset into one");
    assert_eq!(root, d.cr3 & paging::FRAME, "and it is the table the CR3 write named");
    let live = pool_frames() + ctx::parked();
    ctx::retire(5, dir);
    assert_eq!(pool_frames() + ctx::parked(), live + 1, "and the table is back, parked or given, never lost");

    // Empty the ring, so the next build has to ask the allocator for a page.
    let parked = ctx::parked();
    let dirs: Vec<u64> = (0..parked + 1).map(|i| new_dir(0, 0x4_0000_0000 + (i as u64) * paging::PAGE)).collect();
    for d in dirs[..parked].iter() {
        ctx::switch(5, *d);
    }
    assert_eq!(ctx::parked(), 0, "the ring is what a build asks first, and it is empty now");

    let was = ctx::current(5);
    let free_before = pool_frames();
    TAKE_SPOOF.store(8, Ordering::Relaxed);
    let bad = ctx::switch(5, dirs[parked]);
    assert_eq!(bad.cr3, 0, "a frame 8 bytes off a boundary is refused as a root");
    assert_eq!(ctx::current(5), was, "and the core is left on what it really runs");
    assert_eq!(SPOOF_DROPPED.swap(0, Ordering::Relaxed), 1, "the refused frame was given back, not kept");
    unspoof();
    assert_eq!(pool_frames(), free_before, "and the pool is whole again");
    let good = ctx::switch(5, dirs[parked]);
    assert!(good.built && good.cr3 != 0, "the same directory builds off a real page");
    assert_eq!(words_at(dirs[parked])[CFG.root_at] & 0xFFF, 0);
    ctx::retire(5, dirs[parked]);
}

/// A clone is of the whole boot table, not of its negative half. This kernel
/// runs identity-mapped in the low half - text, heap, RAM and the 64-bit BARs
/// are in slots under the window - so a root that copied only `KERNEL_FIRST..`
/// left the kernel unmapped the moment it was loaded, and the fault came as an
/// instruction fetch with nobody left to take it. (Orchestrator, 14 Dec.)
/// The boot code claims a top-level page-directory-pointer table for every slot a
/// physical address can name, while nothing has cloned the kernel half, so that a
/// driver mapping a BAR after the first program ran - the Intel HDA's `finish()`,
/// which is after ready and after a shell - finds a slot to grow inside instead of
/// meeting `Error::Closed`. Three things are checked: the counting and the refusal,
/// the primitive that claims a slot and what it leaves behind, and the property the
/// whole design rests on, that a slot claimed before the first clone is carried by
/// every clone and can be mapped inside afterwards.
/// A release from another core must not be able to make a core wait, so
/// `ctx::eject` stands a core off a directory it is running and leaves the freeing of
/// the tables to that core's next switch or its next shootdown answer. Parking is the
/// whole difference: until the drain, the root table is still a root, its token still
/// valid, and nothing at all has been given back to the pool.
#[test]
fn a_stepped_off_core_parks_the_release_for_its_next_switch() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let d = ctx::switch(3, dir);
    assert_ne!(d.cr3, 0);
    // The count from here on, with the program's root live and therefore out of it.
    let built = pool_frames() + ctx::parked();
    let reloaded = reload_count();
    assert!(ctx::eject(3, dir), "core 3 was standing on it");
    assert_eq!(reload_count(), reloaded + 1, "the step off is one CR3 write, and it is the only work done now");
    assert_eq!(paging::tlb::LAST_CR3.load(Ordering::Relaxed) & paging::FRAME, kernel_cr3(), "the core is back on the boot table");
    assert_eq!(ctx::current(3), 0, "and it answers for nothing");
    assert_eq!(ctx::parked_releases(3), 1, "the directory is parked, not freed");
    assert_ne!(words_at(dir)[CFG.token_at], 0, "still a live root, with a token a warm entry can hit on");
    assert_eq!(pool_frames() + ctx::parked(), built, "parking hands nothing back, because it has freed nothing");
    // Any other switch drains it, and the drain is the same teardown the caller
    // could not be made to wait for.
    let other = new_dir(0, 0x8_0000_0000);
    ctx::switch(3, other);
    assert_eq!(ctx::parked_releases(3), 0, "the parked release was made on the way in");
    assert_eq!(words_at(dir)[CFG.token_at], 0, "and the directory is now refused by the engine");
    // What became of the frames is the retire test's business (`retiring_the_context_
    // a_core_is_running_...`), and the drain is the same `retire`: a second count here
    // would only re-measure the pool against how many roots the ring had room for.
    ctx::retire(3, other);
}

/// The release usually comes from another core - `smp::release` runs on whichever core
/// dropped the last reference - and a CR3 write lands on the core that executes it. So
/// the caller steps nothing off and clears no claim: the target keeps answering for
/// the root it is really still running, and only the park is recorded. Its own drain
/// then steps off before the teardown. Without that order a core freed the root still
/// in its CR3, and the `build_root` of the same switch took the frame back off the ring
/// and zeroed it under the core (the 12-second triple fault of 14 Dec).
#[test]
fn an_eject_from_another_core_leaves_the_step_off_to_the_core_running_it() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(3, dir);
    let reloaded = reload_count();
    assert!(ctx::eject(0, dir), "core 3 was standing on it");
    assert_eq!(reload_count(), reloaded, "core 0 writes no CR3: the only one it could change is its own");
    assert_eq!(ctx::current(3), dir, "core 3 still answers for the root it is really running");
    assert_eq!(ctx::parked_releases(3), 1, "and the release waits on core 3");
    assert_ne!(words_at(dir)[CFG.token_at], 0, "nothing torn down yet");
    ctx::drain_parked_here(3);
    assert_eq!(reload_count(), reloaded + 1, "core 3's own drain stepped off, one CR3 write");
    assert_eq!(paging::tlb::LAST_CR3.load(Ordering::Relaxed) & paging::FRAME, kernel_cr3(), "onto the boot table, before the teardown");
    assert_eq!(ctx::current(3), 0);
    assert_eq!(ctx::parked_releases(3), 0);
    assert_eq!(words_at(dir)[CFG.token_at], 0, "and only then torn down");
}

/// The same release drained by core 3's next switch rather than by the explicit call:
/// the switch's drain is the same `retire`, so it too steps off first.
#[test]
fn a_switch_after_a_foreign_eject_steps_off_before_it_frees() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(3, dir);
    let reloaded = reload_count();
    assert!(ctx::eject(1, dir));
    let other = new_dir(0, 0x8_0000_0000);
    ctx::switch(3, other);
    assert!(reload_count() > reloaded, "the drain inside the switch wrote the kernel CR3 before freeing");
    assert_eq!(ctx::parked_releases(3), 0);
    assert_eq!(words_at(dir)[CFG.token_at], 0);
    ctx::retire(3, other);
}

/// A core that is not running the directory has nothing to step off and nothing to
/// park, which is what lets a caller treat `eject` as the only question it needs: did
/// some core have to be moved, and is no core going to be kept waiting.
#[test]
fn ejecting_a_directory_no_core_is_running_leaves_the_rows_alone() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let reloaded = reload_count();
    assert!(!ctx::eject(3, 0), "no directory, no work, no answer that anything moved");
    assert!(!ctx::eject(3, dir), "a directory nobody runs");
    assert_eq!(ctx::parked_releases(3), 0, "and no core is left holding anything");
    assert_eq!(reload_count(), reloaded, "which cost no CR3 write on any core");
    assert!(ctx::parked_release(3).is_none(), "and nothing to take back out");
    ctx::switch(3, dir);
    assert!(ctx::eject(3, dir), "run it first and the same call says yes");
    assert_eq!(ctx::parked_releases(3), 1);
    assert_eq!(ctx::parked_release(3), Some(dir), "the caller gets the directory whose pointer it has to clear");
    assert_eq!(ctx::parked_releases(3), 0);
    assert_eq!(words_at(dir)[CFG.token_at], 0, "taken down by the take-back");
}

/// The one case that has to be right: a task stepped off and woken before its core
/// got around to freeing it. The park slot is skipped, not honoured, because the
/// alternative is pulling the table out from under the CR3 write that is about to load
/// it - which is the triple fault this whole rule exists to avoid.
#[test]
fn a_woken_task_takes_back_a_parked_directory_and_stays_warm() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(3, dir);
    let before = pool_frames() + ctx::parked();
    let token = words_at(dir)[CFG.token_at];
    assert!(ctx::eject(3, dir));
    assert_eq!(words_at(dir)[CFG.token_at], token, "eject alone did not make the directory invalid");
    let back = ctx::switch(3, dir);
    assert!(back.hit && !back.flush && !back.built, "the same task, the same translations, nothing rebuilt");
    assert_eq!(ctx::parked_releases(3), 0, "the parked release was for this very directory, so it is gone");
    assert_eq!(words_at(dir)[CFG.token_at], token, "and the token it hit on is the one it was born with");
    assert_eq!(pool_frames() + ctx::parked(), before, "nothing spent, nothing freed");
    ctx::retire(3, dir);
    assert_eq!(pool_frames() + ctx::parked(), before + 1, "until it is retired for good: the root to the ring");
}

#[test]
fn a_claimed_root_slot_is_carried_by_every_clone_that_follows() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    // The suite's CPUID reports 40 physical address bits - the 5070's width, which
    // is what puts the 64-bit BAR window at 0xC0_0000_0000 - so boot has two slots
    // to claim: 0 for RAM and 1 for the window.
    let mut be = Mem::new(8);
    let root = be.take().unwrap();
    {
        let mut m = Mapper::new(&mut be, root, false);
        m.zero_table(root);
    }
    put(&be, root, 0, 0x9000 | paging::PRESENT | paging::WRITABLE);
    crate::entry::KERNEL_CR3.store(root, Ordering::Relaxed);
    // The suite lock is held by the guard above, so nothing else is in the engine
    // while this runs, and the engine was reset for it: the half-closed flag is a
    // machine-wide counter that any test that clones bumps, and what used to make
    // this test branch on it was the order the tests happened to run in. It is open
    // here because this test has cloned nothing, and the closed answer is checked
    // below, on a table of its own, once a program has run.
    assert!(!ctx::kernel_half_is_closed(), "a fresh engine has cloned nothing, so boot may still claim its slots");
    assert_eq!(paging::prepopulate_with(&mut be), (1, 1, 0), "the RAM slot was already there, the BAR window was not, and claiming it cost one frame");
    assert_eq!(
        paging::prepopulate_with(&mut be),
        (2, 0, 0),
        "the same call a second time finds both slots and spends nothing"
    );
    let claimed = word(&be, root, 1) & paging::FRAME;
    assert_ne!(claimed, 0, "and the entry names a frame, claimed here");
    assert_eq!(word(&be, root, 1) & paging::USER, 0, "with the caller's path bits, and no user bit on a kernel table");
    assert!((0..paging::ENTRIES).all(|i| word(&be, claimed, i) == 0), "a claimed slot maps nothing yet");
    assert_eq!(probe(&mut be, root, (paging::ENTRIES as u64) * paging::PAGE_1G + 0x1000), None, "and nothing translates through it");
    assert_eq!(claim(&mut be, root, paging::ENTRIES), Err(Error::OutOfRange), "and only a top-level index is claimable");
    put(&be, root, 2, 0x4000 | paging::PRESENT | paging::WRITABLE | paging::LARGE);
    assert_eq!(claim(&mut be, root, 2), Err(Error::Mapped), "a 1 GiB page in the root is not a slot claiming can do anything about");

    // Now the boot-time shape on the machine's own boot table, with the claimed
    // table from the pool so the engine can look inside it.
    let pdpt = take_frame().expect("a pool frame for the claimed slot");
    words_at(pdpt).fill(0);
    let _slot0 = BootSlot::set(0, 0x9000 | paging::PRESENT | paging::WRITABLE);
    let _slot1 = BootSlot::set(1, pdpt | paging::PRESENT | paging::WRITABLE);
    crate::entry::KERNEL_CR3.store(kernel_cr3(), Ordering::Relaxed);
    assert_eq!(
        paging::prepopulate_kernel_pdpts(),
        (2, 0, 0),
        "with both slots there, the call again finds two and creates nothing"
    );
    let dir = new_dir(0, 0x4_0000_0000);
    let d = ctx::switch(3, dir);
    assert_ne!(d.cr3, 0, "the program starts with a copy of what the kernel has");
    let clone = frame_words(d.cr3 & paging::FRAME);
    assert_eq!(clone[1] & paging::FRAME, pdpt, "the slot boot claimed is in the clone, naming the same table");
    assert_eq!(
        clone[1],
        frame_words(kernel_cr3())[1] | paging::GLOBAL,
        "copied with the kernel's own bits and the global bit PGE earns it, no user bit"
    );
    // A driver's window put into that slot after the clone is seen through it, because
    // the table the slot names is shared and no copy of a pointer hides it.
    let va = (paging::ENTRIES as u64) * paging::PAGE_1G + 0x4000;
    let leaf = take_frame().expect("a frame to hand a driver");
    {
        let mut backend = Machine;
        let mut after = Mapper::new(&mut backend, kernel_cr3(), false).boot_root();
        after.map_4k(va, leaf, Prot::DEVICE).unwrap();
        assert_eq!(after.translate(va).unwrap().frame, leaf, "mapped through the kernel root");
        assert_ne!(clone[1], 0, "and the program's root still names that same level-3 table");
        assert_ne!(words_at(pdpt)[0] & paging::PRESENT, 0, "grown below the claimed entry, as descend allows");
        assert_eq!(after.ensure_root_table(3, Prot::DATA), Err(Error::Closed), "a slot nobody claimed stays refused");
    }
    // The boot call, run after a clone exists, is refused in the same way by the
    // guard it installs: claiming is boot-time work, not a way around the rule.
    {
        let mut guarded = Mapper::new(&mut be, root, false).boot_root();
        assert_eq!(guarded.ensure_root_table(3, Prot::DATA), Err(Error::Closed), "boot code cannot claim a late slot either");
    }
    // And the same boot call on a table with nothing claimed yet, which is the
    // shape the closed half was written to refuse: it creates nothing and gives
    // up both slots, counted rather than silent.
    {
        let mut shut = Mem::new(8);
        let sroot = shut.take().expect("a frame for a closed-half root");
        Mapper::new(&mut shut, sroot, false).zero_table(sroot);
        crate::entry::KERNEL_CR3.store(sroot, Ordering::Relaxed);
        assert_eq!(paging::prepopulate_with(&mut shut), (0, 0, 2), "with a clone out there, boot claims nothing and refuses both slots");
        crate::entry::KERNEL_CR3.store(0, Ordering::Relaxed);
    }
    // Four frames leave the pool here: the claimed table, the two levels the
    // driver's map grew below it, and the frame handed to it. The guard restores the
    // boot slot to empty, so nothing can reach them to free them. The suite's counts
    // are relative to what a test spent and the pool is thousands of frames, so this
    // is the tidiness trade, stated rather than chased with index arithmetic.
    give_frame(leaf);
    crate::entry::KERNEL_CR3.store(0, Ordering::Relaxed);
    ctx::retire(3, dir);
}

#[test]
fn a_root_clone_carries_the_low_half_of_the_boot_table() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let boot = frame_words(kernel_cr3());
    assert_eq!(boot[3], 0, "the test machine's boot table has nothing in slot 3 yet");
    boot[3] = 0x9000 | paging::PRESENT | paging::WRITABLE;
    let dir = new_dir(0, 0x6_0000_0000);
    let d = ctx::switch(3, dir);
    assert_ne!(d.cr3, 0, "a program's root was built");
    let root = frame_words(d.cr3 & paging::FRAME);
    assert_eq!(root[3] & !paging::GLOBAL, boot[3], "the low identity map came with it");
    assert_eq!(root[3] & paging::GLOBAL, if paging::global_pages_enabled() { paging::GLOBAL } else { 0 }, "and it claims to be global only because these cores honour the bit");
    assert_eq!(root[CFG.root_slot], dir | paging::PRESENT | paging::WRITABLE | paging::USER, "and the one slot the window owns is the program's");
    let differs: Vec<usize> = (0..paging::ENTRIES)
        .filter(|&i| root[i] & !paging::GLOBAL != boot[i] & !paging::GLOBAL)
        .collect();
    assert_eq!(differs, [CFG.root_slot], "the window's slot is the only difference between a user root and the kernel's table");
    for i in 0..paging::ENTRIES {
        if i == CFG.root_slot {
            continue;
        }
        if boot[i] & paging::PRESENT == 0 {
            assert_eq!(root[i], 0, "slot {i}: an empty boot slot is an empty clone");
        } else {
            assert_eq!(root[i] & !paging::GLOBAL, boot[i] & !paging::GLOBAL, "slot {i}: the clone carries the kernel's entry");
        }
    }
    ctx::retire(3, dir);
    frame_words(kernel_cr3())[3] = 0;
}

/// The window's own root entry must be empty in the kernel's table: a clone
/// that overwrote it would take a device window or a RAM mapping away from the
/// drivers that use it, and the `assert`s in `mmu.rs` say the window was chosen
/// so that nothing the kernel maps can reach it. If the assumption ever breaks,
/// the engine's answer is to refuse the context, not to draw over the kernel's
/// entry.
#[test]
fn a_kernel_that_maps_the_window_slot_gets_no_context() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let boot = frame_words(kernel_cr3());
    assert_eq!(boot[CFG.root_slot], 0, "the test machine keeps the window slot empty, as the kernel must");
    let whole = pool_frames() + ctx::parked();
    let taken = BootSlot::set(CFG.root_slot, 0x9000 | paging::PRESENT | paging::WRITABLE | paging::USER);
    let dir = new_dir(0, 0x7_0000_0000);
    let d = ctx::switch(3, dir);
    assert_eq!(d.cr3, 0, "the window slot is taken, so no root can hang a directory from it");
    assert_eq!(words_at(dir)[CFG.root_at], 0, "and the directory page was not claimed");
    // Three pages for the directory, and nothing else: the table it would have
    // built came back, whether it came from the pool or from the ring.
    assert_eq!(pool_frames() + ctx::parked(), whole - 3, "the refused page came back, not the accepted one kept");
    assert_eq!(frame_words(kernel_cr3())[CFG.root_slot] & !paging::GLOBAL, 0x9000 | paging::PRESENT | paging::WRITABLE | paging::USER, "and the kernel's own entry was left alone");
    drop(taken);
    let ok = ctx::switch(3, dir);
    assert!(ok.built && ok.cr3 != 0, "free the slot and the same directory builds");
    assert_eq!(frame_words(ok.cr3 & paging::FRAME)[CFG.root_slot], dir | paging::PRESENT | paging::WRITABLE | paging::USER, "hung from the one entry the base names, in a table of its own");
    ctx::retire(3, dir);
}

#[test]
fn a_recycled_directory_page_gives_its_root_table_back() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let before = pool_frames() + ctx::parked();
    let first = ctx::switch_and_load(2, dir);
    assert!(first.built);
    let one = pool_frames() + ctx::parked();
    assert!(one < before, "the program cost pages");
    // The shared layer is done with the address space and does not tell this
    // module: the page goes back to the allocator, is zeroed, and comes around
    // to a new program. Only the core that had the entry can notice.
    words_at(dir).fill(0);
    let second = ctx::switch_and_load(2, dir);
    assert!(second.built, "the page is a new program's, so a new root");
    // The old table costs the machine nothing, which is the whole claim - and it is
    // the *write* that moves the core off the old root that frees it, one step after
    // the new one was taken from the pool, because a table in a CR3 is not dead yet
    // however stale its entry looks. Same frame, back in the ring by the time the
    // switch has landed, paying for the next program.
    assert_eq!(pool_frames() + ctx::parked(), one, "and the old table came back with the write");
    assert!(ctx::stats(2).reclaimed > 0, "and the engine said so");
    assert_ne!(words_at(dir)[CFG.token_at], first.pcid as u64, "a token of its own");
    ctx::retire(2, dir);
    // A page can also be thrown away rather than reused, and the same rule
    // holds: nothing is waiting for a table no CR3 can name.
    words_at(dir).fill(0);
    assert!(ctx::switch_and_load(2, dir).built);
    ctx::retire(2, dir);
}

#[test]
fn the_kernel_load_carries_an_id_only_where_one_is_legal() {
    let _e = Engine::on();
    let boot = kernel_cr3();
    let on = ctx::switch(6, 0);
    assert_eq!(on.cr3, boot | PCID_KERNEL as u64 | paging::CR3_NO_FLUSH, "tagged: the kernel's own id, and bit 63");
    assert_eq!(on.cr3 & paging::CR3_NO_FLUSH, paging::CR3_NO_FLUSH, "the kernel context is never cold");
    assert!(!on.flush && !on.hit, "no cache entry is involved in the kernel load, and nothing is dropped");
    ctx::init(&CFG, 6, false);
    let off = ctx::switch(6, 0);
    ctx::init(&CFG, 6, true);
    assert_eq!(off.cr3 & paging::PCID_MASK, 0, "untagged: CR3's low twelve bits are reserved, so a tag there is a general protection fault on the write");
    assert_eq!(off.cr3, boot, "the bare table");
    assert_eq!(off.cr3 & paging::CR3_NO_FLUSH, 0, "and no bit 63 either, which is reserved with PCIDs off");
    assert!(off.flush, "which is the flush this path pays for every switch");
}

/// A core with PCIDs and no `invpcid` is the machine this port boots, and on such a
/// core the opcode is undefined: a flush that reached for it would take a `#UD` in
/// the middle of a removal, where nothing can report it usefully. The config is the
/// permission rather than a report, so the id-named flush falls back to the write
/// the core always has - which drops the loaded context and every paging-structure
/// cache, more than the id flush would and never less than the caller asked for.
#[test]
fn a_flush_of_one_context_without_the_instruction_takes_the_write() {
    let _e = Engine::on();
    let before = (
        paging::tlb::INVPCIDS.load(Ordering::Relaxed),
        paging::tlb::RELOADS.load(Ordering::Relaxed),
    );
    paging::flush_context(paging::cr3_for(kernel_cr3(), PCID_KERNEL, false));
    let after = (
        paging::tlb::INVPCIDS.load(Ordering::Relaxed),
        paging::tlb::RELOADS.load(Ordering::Relaxed),
    );
    assert_eq!(after.0, before.0, "not one invpcid on a machine the config says has none, whatever id the value carried");
    assert_eq!(after.1, before.1 + 1, "and the flush still happened, as the write this core can always do");
    assert_eq!(
        paging::tlb::LAST_CR3.load(Ordering::Relaxed),
        paging::tlb::RELOADED_CURRENT,
        "on the table it already stands, never on the one being edited"
    );
}

#[test]
fn a_whole_context_flush_writes_the_program_s_own_root_not_the_boot_table() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let me = ctx::switch(1, dir);
    ctx::switch(2, dir);
    let root = me.cr3 & paging::FRAME;
    assert_ne!(root, kernel_cr3(), "a table of its own, or the test proves nothing");
    clear_ipis();
    let (reloaded, invlpgs) = (reload_count(), invlpg_count());
    // A removal big enough that the answer is one write to CR3 rather than nine
    // thousand `invlpg`s, announced to core 2, which is running the same
    // directory and has to flush it where it stands.
    assert_ne!(ctx::unmap(1, WINDOW_BASE, WINDOW_BASE + 8192 * paging::PAGE).0, 0);
    assert_eq!(invlpg_count(), invlpgs, "past the threshold there is no per-page loop at all");
    assert_eq!(reload_count(), reloaded + 1, "and exactly one write here");
    let cr3 = paging::tlb::LAST_CR3.load(Ordering::Relaxed);
    assert_eq!(cr3 & paging::FRAME, root, "the write named the program's root, not the boot table");
    assert_eq!(cr3 & paging::CR3_NO_FLUSH, 0, "and asked for the flush as it went");
    let reloaded = reload_count();
    assert_eq!(ctx::on_shootdown(2), 1, "core 2 was told about one range");
    assert_eq!(reload_count(), reloaded + 1, "and answered it with one write of its own");
    let cr3 = paging::tlb::LAST_CR3.load(Ordering::Relaxed);
    assert_eq!(cr3 & paging::FRAME, root, "the same program's root: reloading the boot table would drop the running program out from under its own next instruction");
    assert_eq!(cr3 & paging::CR3_NO_FLUSH, 0, "cold, which is what a shootdown costs the core that was told");
    assert_ne!(cr3 & paging::PCID_MASK, 0, "under an id, so the other contexts on that core stay");
    ctx::retire(1, dir);
    ctx::retire(2, dir);
}


#[test]
fn a_core_told_about_a_directory_it_stopped_running_answers_without_a_write() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let other = new_dir(1, 0x5_0000_0000);
    ctx::switch(5, dir);
    ctx::switch(6, dir);
    clear_ipis();
    let (seq, mask) = ctx::unmap(5, WINDOW_BASE + GIB, WINDOW_BASE + GIB + paging::PAGE);
    assert_ne!(seq, 0, "core 6 was running it");
    assert_eq!(mask, 1 << 6);
    // Core 6 is on the interrupt's way before it takes it, which is the only way
    // a named core stops running the directory it was told about.
    ctx::switch(6, other);
    let reloaded = reload_count();
    assert_eq!(ctx::on_shootdown(6), 1, "it was told, and it answers");
    assert_eq!(reload_count(), reloaded, "but it is running a different program, so it flushed nothing");
    let back = ctx::switch(6, other);
    assert!(back.hit && !back.flush, "and that context is still warm, because nothing in it moved");
    let mut freed = 0;
    assert_eq!(ctx::drain(|_| freed += 1), 0, "nothing was held for it, because nothing was freed");
    assert_eq!(freed, 0);
    ctx::retire(5, dir);
    ctx::retire(6, other);
}

fn reload_count() -> u64 {
    paging::tlb::RELOADS.load(Ordering::Relaxed)
}

fn invlpg_count() -> u64 {
    paging::tlb::INVLPGS.load(Ordering::Relaxed)
}

#[test]
fn retiring_the_context_a_core_is_running_steps_it_back_onto_the_kernel() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let before = pool_frames() + ctx::parked();
    ctx::switch(3, dir);
    let reloaded = reload_count();
    ctx::retire(3, dir);
    assert_eq!(reload_count(), reloaded + 1, "one write, to the kernel root, before the table is let go of");
    assert_eq!(paging::tlb::LAST_CR3.load(Ordering::Relaxed) & paging::FRAME, kernel_cr3(), "the core stands on the boot table, not on a table about to be zeroed under it");
    assert_eq!(ctx::current(3), 0, "and it answers for nothing");
    assert_eq!(pool_frames() + ctx::parked(), before, "the root is parked again, and the window tables stay the caller's");

    // A reborn program, as the shared layer does it: the directory page comes
    // back zeroed and is filled afresh, because the tables the last owner hung
    // under it were given up with it. The slot points at an address outside the
    // pool here, which is how the test says "not mine to free, and not mine to
    // hand back either".
    words_at(dir).fill(0);
    words_at(dir)[0] = dir_entry(0x9_0000);
    let back = ctx::switch(3, dir);
    assert!(back.built && back.flush && !back.hit, "a program reborn on the same page");
    assert_eq!(pool_frames() + ctx::parked(), before - 1, "the parked root came out of the ring, so one frame less rests in either");
    ctx::retire(3, dir);
    assert_eq!(pool_frames() + ctx::parked(), before, "and it is the same count as after the first death, so the cycle is closed: root in the ring, and a table outside the pool handed to nobody");
}

/// Map one 4 KiB page on `root`, and let the mapper go again, so the caller can see what
/// the mapping cost in frames.
fn map_once(be: &mut Mem, root: u64, at: u64, frame: u64) {
    Mapper::new(be, root, false).map_4k(at, frame, Prot::DATA).unwrap();
}

/// The same, taking one page away.
fn unmap_once(be: &mut Mem, root: u64, at: u64) {
    Mapper::new(be, root, false).unmap(at, 0x1000).unwrap();
}

/// What a demand fault costs in tables, which is the number behind the claim that a large
/// reservation is free until it is touched. A first page in a gigabyte whose PDPT slot was
/// claimed at boot buys the directory and one page table; the first page of each later
/// 2 MiB range in that gigabyte buys the page table alone; the second and later pages of a
/// range buy nothing; and a range that was mapped and emptied buys nothing to fill again,
/// because an emptied table stays. AArch64, three levels and a 1 GiB top entry, lands on
/// the same two numbers.
#[test]
fn the_first_page_of_a_2_mib_range_costs_one_frame_and_the_rest_cost_nothing() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let root = be.take().expect("a frame for the root table");
    {
        Mapper::new(&mut be, root, false).zero_table(root);
    }
    claim(&mut be, root, 0).unwrap();
    let base = be.used(64);
    map_once(&mut be, root, 0x1000, 0x2000);
    assert_eq!(be.used(64) - base, 2, "a fresh gigabyte with its PDPT slot claimed at boot: the page directory and one page table, nothing above");
    map_once(&mut be, root, 0x2000, 0x3000);
    map_once(&mut be, root, 0x3000, 0x4000);
    assert_eq!(be.used(64) - base, 2, "the second and third page of the same 2 MiB range are free");
    map_once(&mut be, root, 0x20_1000, 0x5000);
    assert_eq!(be.used(64) - base, 3, "the first page of the next 2 MiB range costs the page table alone");
    map_once(&mut be, root, 0x20_2000, 0x6000);
    assert_eq!(be.used(64) - base, 3, "and a second page in it is free again");
    unmap_once(&mut be, root, 0x20_2000);
    map_once(&mut be, root, 0x20_2000, 0x7000);
    assert_eq!(be.used(64) - base, 3, "the table outlives its last mapping, so refilling the range is free");
    claim(&mut be, root, 1).unwrap();
    assert_eq!(be.used(64) - base, 4, "claiming the next gigabyte's PDPT slot is one frame, the same call the boot makes");
    map_once(&mut be, root, 0x4000_1000, 0x8000);
    assert_eq!(be.used(64) - base, 6, "and touching it buys directory plus table, two frames, once per gigabyte");
}

/// One `map_4k` through the suite's machine, on a root the engine built.
fn map_machine(root: u64, at: u64, frame: u64) {
    Mapper::new(&mut Machine, root, false).map_4k(at, frame, Prot::DATA).unwrap();
}

/// One `unmap` through the same machine.
fn unmap_machine(root: u64, at: u64) {
    Mapper::new(&mut Machine, root, false).unmap(at, paging::PAGE).unwrap();
}

/// The engine owns one frame per address space, the root, and a death gives back
/// exactly that. The directory page and every table below it belong to the task
/// layer (`Space { dir: Block, tables: Vec<Block> }`, freed by `Block::drop` on both
/// ports). A walk that also freed them here (gap 9, 14 Dec) freed each of them twice,
/// and read the engine's own words in the directory page as if they were tables.
#[test]
fn a_dying_address_space_gives_back_its_root_and_never_the_callers_tables() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let pd = frame_words(dir)[0] & paging::FRAME;
    let pt = frame_words(pd)[7] & paging::FRAME;
    assert_ne!(pt, 0, "the fixture hangs a page directory and a page table");
    ctx::switch(2, dir);
    let live = pool_frames() + ctx::parked();
    ctx::retire(2, dir);
    assert_eq!(pool_frames() + ctx::parked(), live + 1, "the root, and nothing else");
    assert_ne!(frame_words(dir)[0], 0, "the caller's directory still names its table");
    assert_ne!(frame_words(pd)[7], 0, "the caller's page directory is untouched");
    assert_ne!(frame_words(pt)[9], 0, "and so is its page table");
}

/// A map/unmap loop over fresh 2 MiB ranges is flat in frames: the page table each
/// range needs is spent on the mapping and back on the unmapping, so the count is the
/// same after a thousand ranges as after one. The two that remain are the directory
/// and the pointer table, which stay for as long as the address space does. This is
/// the shape a wasm code range or a jemalloc arena makes over and over.
#[test]
fn a_map_unmap_loop_over_fresh_2_mib_ranges_ends_where_it_started() {
    let _p = Pge::locked();
    let mut be = Mem::new(64);
    let root = be.take().expect("a frame for the root table");
    {
        Mapper::new(&mut be, root, false).zero_table(root);
    }
    claim(&mut be, root, 0).unwrap();
    map_once(&mut be, root, 0x1000, 0x2000);
    unmap_once(&mut be, root, 0x1000);
    let base = be.used(64);
    assert_eq!(base, 2, "a page directory and a page table survive one cycle, and the cycle returned both tables it spent");
    for k in 0..24u64 {
        let at = 0x20_0000 * (k + 1) + 0x1000;
        map_once(&mut be, root, at, 0x3000 + k * paging::PAGE);
        unmap_once(&mut be, root, at);
        assert_eq!(be.used(64), base, "{k} cycles, and the machine is no poorer than after the first");
    }
}


/// An entry that is cleared is the last thing that ever knew its root, so eviction of
/// a stale one returns it, and that root pays for the next program on the core: with
/// the frame back in the ring the ninth program costs the machine nothing, where
/// without it the pool is one page poorer for the rest of the boot. The directory pages
/// are zeroed here the way `Space::new` zeroes a page it has taken back, which is the
/// state that makes an entry stale.
#[test]
fn an_evicted_entry_pays_for_the_next_program() {
    let _e = Engine::on();
    ctx::init(&CFG, 1, true);
    for k in 0..ctx::held_ids(1).len() {
        let dir = new_dir(0, 0x4_0000_0000 + (k as u64) * paging::PAGE_1G);
        assert_ne!(ctx::switch(1, dir).cr3, 0, "program {k} is running on core 1");
        words_at(dir)[CFG.token_at] = 0;
    }
    let dir = new_dir(0, 0x9_0000_0000);
    let before = pool_frames() + ctx::parked();
    assert_ne!(ctx::switch(1, dir).cr3, 0, "the ninth program on one core, with a full cache");
    assert_eq!(pool_frames() + ctx::parked(), before, "one evicted root came back and paid for it");
    ctx::init(&CFG, 1, true);
}

/// An entry that is still live is not stale and the engine may not take its root:
/// evicting a running program's entry costs the pool one frame, because the frame it
/// held is still that program's. This is the negative half of the rule, and the half
/// that keeps `free_slot` from handing a live root to the next program.
#[test]
fn an_evicted_entry_that_is_still_live_keeps_its_root() {
    let _e = Engine::on();
    ctx::init(&CFG, 4, true);
    for k in 0..ctx::held_ids(4).len() {
        let dir = new_dir(0, 0x4_0000_0000 + (k as u64) * paging::PAGE_1G);
        assert_ne!(ctx::switch(4, dir).cr3, 0, "program {k} is running on core 4");
    }
    let dir = new_dir(0, 0x9_0000_0000);
    let before = pool_frames() + ctx::parked();
    assert_ne!(ctx::switch(4, dir).cr3, 0, "the ninth program on core 4");
    assert_eq!(pool_frames() + ctx::parked(), before - 1, "eight live roots are still eight live roots, so this one came from the pool");
    ctx::init(&CFG, 4, true);
}

/// Retiring from a core that is not the one running the directory may not free the
/// root: the other core is standing on it and a CR3 write here cannot move it. The
/// release is parked on the row that runs it, which steps off and frees it on its own
/// next switch - the same division of labour `eject` uses, and the reason a
/// `forget_root` in a `Drop` is safe whatever the release answered.
#[test]
fn retiring_a_root_another_core_runs_parks_it_there() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    ctx::switch(2, dir);
    // The next program is built before the release is measured, because building it
    // costs three caller-owned pages and the check is about the engine's frame.
    let other = new_dir(0, 0x9_0000_0000);
    let live = pool_frames() + ctx::parked();
    ctx::retire(0, dir);
    assert_eq!(ctx::current(2), dir, "core 2 still answers for the root it is really running");
    assert_eq!(ctx::parked_releases(2), 1, "the release waits on core 2, not on the core that dropped it");
    assert_ne!(root_of_dir(dir), 0, "nothing was torn down, so the page still names its root");
    assert_eq!(pool_frames() + ctx::parked(), live, "and no frame came back yet");
    assert_ne!(ctx::switch(2, other).cr3, 0, "core 2 goes on to another program");
    assert_eq!(ctx::parked_releases(2), 0, "its drain took the parked release");
    assert_eq!(root_of_dir(dir), 0, "torn down there, with the step off done first");
    assert_eq!(pool_frames() + ctx::parked(), live, "the root came back into the ring and the drain spent nothing extra");
}

/// A core that clears its own parking slots never puts anything into another core's.
/// On the machine the other core may finish between the look and the entry: it steps
/// off, tears the root down, answers the release, and the late entry then waits for a
/// directory page that has gone back to the heap. Here core 2 stands on the directory
/// without an entry of its own, which is what core 1 saw in that moment.
#[test]
fn a_drain_parks_nothing_on_another_core() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    let other = new_dir(0, 0x9_0000_0000);
    ctx::switch_and_load(1, dir);
    assert!(ctx::eject(0, dir), "core 1 runs it and gets the only entry");
    ctx::switch_and_load(2, dir);
    ctx::drain_parked_here(1);
    assert_eq!(ctx::parked_releases(1), 0, "core 1 is done with it");
    assert_eq!(ctx::held_by(dir), 1 << 2, "only core 2 is left, and by its own claim");
    assert_eq!(ctx::parked_releases(2), 0, "nothing was queued on core 2");
    assert_ne!(root_of_dir(dir), 0, "and the root stays while core 2 stands on it");
    ctx::switch_and_load(2, other);
    assert_eq!(ctx::held_by(dir), 0, "nobody holds it, so the page may go");
    ctx::retire(2, dir);
    assert_eq!(root_of_dir(dir), 0, "the last answer tears it down");
    assert_eq!(ctx::parked_releases(1) + ctx::parked_releases(2), 0, "and nothing is left that could touch the page later");
}

/// Two cores meeting a directory for the first time both build a root, and one of them
/// has claimed the page but not written its root yet when the other looks. The second
/// core gets a root all the same: refusing the switch there would end a program that has
/// done nothing wrong.
#[test]
fn a_core_that_meets_a_half_built_directory_still_gets_a_root() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    words_at(dir)[CFG.token_at] = 0x1_0000;
    let d = ctx::switch_and_load(1, dir);
    assert_ne!(d.cr3, 0, "the switch happens");
    assert_eq!(d.cr3 & paging::FRAME, root_of_dir(dir), "on the root the page names");
    let before = pool_frames() + ctx::parked();
    let second = ctx::switch_and_load(2, dir);
    assert_eq!(second.cr3 & paging::FRAME, root_of_dir(dir), "one root for the address space, whoever built it");
    assert_eq!(pool_frames() + ctx::parked(), before, "and no second table");
}

/// The same rule at the other place an entry dies: an id coming round the ring
/// clears the entry that held it, and a stale one gives up its root then. The wrap
/// is 4093 switches away against a cache of eight and a test cannot walk there, so
/// this one moves the core's own cursor - `ctx::set_next_id`, test-only, like the
/// reset - and lands on the wrap. `free_slot`'s eviction is the same rule at the
/// other call site, and the case above covers that one.
#[test]
fn a_recycled_id_takes_the_stale_root_with_it() {
    let _e = Engine::on();
    ctx::init(&CFG, 5, true);
    // Put the program on the last id the ring has, so the next take wraps.
    ctx::set_next_id(5, PCID_LAST);
    let dir = new_dir(0, 0x4_0000_0000);
    let d = ctx::switch_and_load(5, dir);
    assert_ne!(d.cr3, 0, "one program on core 5");
    assert_eq!(d.pcid, PCID_FIRST, "the wrap took the first id of a new round");
    assert_eq!(d.cr3 & paging::CR3_NO_FLUSH, 0, "the first load of a round-two id asks for the flush, which is the whole reason a recycled id needs no invalidation of its own");
    assert_eq!(ctx::held_ids(5).iter().filter(|&&i| i != 0).count(), 1, "one id held");
    // The address space dies without a retire, as the shared layer's last reference
    // does: the page goes back, is zeroed, and comes round to somebody else. Only
    // this core knows, and only when its id comes back round.
    words_at(dir).fill(0);
    let other = new_dir(0, 0x9_0000_0000);
    let before = pool_frames() + ctx::parked();
    ctx::set_next_id(5, PCID_LAST);
    let wrapped = ctx::switch_and_load(5, other);
    assert_ne!(wrapped.cr3, 0, "the next program on the core");
    assert_eq!(wrapped.pcid, d.pcid, "under the id the round before it had, one trip round the ring");
    assert_eq!(wrapped.cr3 & paging::CR3_NO_FLUSH, 0, "and loaded with bit 63 clear, so the reuse flushes what the old owner left");
    // The dead root could not be freed while its entry was the one this core stood
    // on, so it rides the write: `switch_and_load` reported the load and the hold came
    // off the row in the same call, which is why the count below is already one.
    assert_eq!(ctx::loaded(5), other, "core 5's CR3 names the new program");
    assert_eq!(ctx::held_ids(5).iter().filter(|&&i| i != 0).count(), 1, "the wrapped id's entry is gone, not merely overwritten");
    assert_eq!(ctx::stats(5).reclaimed, 1, "and the engine said it took one root back");
    assert_eq!(pool_frames() + ctx::parked(), before, "the dead root came back and paid for this program instead of being lost");
    ctx::retire(5, other);
    ctx::init(&CFG, 5, true);
}

/// A release asks the cores that are *running* a directory, and a core that only
/// cached it is left alone: it holds no claim, and its entry is a hint. What must
/// not survive that decision is the entry's root word. Here the dead space's root
/// goes back through the ring, the page comes round again as the next program, and
/// the ring hands that very frame to the new owner - so the caching core's stale
/// entry now names a live root, and `reclaim_dead_entry`, which reads a token
/// mismatch as "nobody will load this table again", parks the frame it is standing
/// on. The sequence needs one core to cache, another to die on, and the allocator
/// to hand the same page address back, which is what a 4 KiB heap block does under
/// a loop of execs; `smpstress` does not churn address spaces, so it never saw it.
#[test]
fn the_core_that_joins_a_reborn_space_leaves_its_root_alone() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let dir = new_dir(0, 0x4_0000_0000);
    assert_ne!(ctx::switch(3, dir).cr3, 0, "core 3 runs the program");
    let away = new_dir(0, 0x8_0000_0000);
    assert_ne!(ctx::switch(3, away).cr3, 0, "and then runs another");
    assert_eq!(ctx::held_ids(3).iter().filter(|&&i| i != 0).count(), 2, "core 3 caches both contexts");

    // The first program dies on core 1. Core 3 is not asked - it is not running
    // the page - and its entry is left behind naming a root nobody will load.
    assert_ne!(ctx::switch(1, dir).cr3, 0, "core 1 ran it too, as a thread does");
    let root = root_of_dir(dir);
    assert_ne!(root, 0, "the program had a root of its own");
    ctx::retire(1, dir);
    assert_eq!(ctx::parked(), 1, "and the engine parked it for the next program");

    // The page is freed and the next address space is born on it: zeroed by the
    // allocator, filled by the loader, and `claim_root` asks the ring before the
    // heap, so it is the same table again. This is the state the suite never
    // reached before - a stale entry whose root is somebody's live root.
    words_at(dir).fill(0);
    words_at(dir)[0] = dir_entry(0x9_0000);
    let live = ctx::switch(1, dir);
    assert_eq!(live.cr3 & paging::FRAME, root, "the reborn program took the recycled table off the ring");
    assert_eq!(ctx::parked(), 0, "the ring is empty again");
    let rest = pool_frames() + ctx::parked();

    // Core 3 comes back to the same page address. The entry is stale by its token,
    // so the engine takes it - and must stop there.
    let join = ctx::switch(3, dir);
    assert_eq!(join.cr3 & paging::FRAME, root, "core 3 joins the program on the table core 1 is running");
    assert_eq!(join.cr3 & paging::CR3_NO_FLUSH, 0, "cold, with bit 63 clear, because that frame has been somebody else's table and the translations must go with it");
    assert_eq!(ctx::parked(), 0, "and the engine parks nothing, because that frame is not free");
    assert_eq!(pool_frames() + ctx::parked(), rest, "no frame moved: a join costs the pool nothing");
    let next = new_dir(0, 0x9_0000_0000);
    let built = ctx::switch(5, next);
    assert_ne!(built.cr3 & paging::FRAME, root, "the next program on a quiet core gets a table of its own, not the one two cores are running");
    assert_eq!(ctx::held_ids(3).iter().filter(|&&i| i != 0).count(), 2, "core 3 is left holding the program it joined and the one it was running");
    assert_eq!(ctx::current(3), dir, "and it is answering for the program it joined");
    ctx::retire(3, away);
}

/// The other half of the same window: `retire` releases the root the directory
/// page names, so an entry left on another core is a reference the engine no
/// longer knows about, and the frame is given away with it. Dropping foreign
/// cached entries at the retire - and only those, never a row's `cur` - is what
/// keeps "the root is in nobody's cache" true after a death, which is the whole
/// premise of `release_stale` and `reclaim_dead_entry`. A core that merely cached
/// the space loses one warm context and pays one cold load; the release IPI it
/// does not get is the point.
#[test]
fn retiring_a_space_drops_the_warm_entry_on_a_core_that_only_cached_it() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let dir = new_dir(0, 0x4_0000_0000);
    assert_ne!(ctx::switch(3, dir).cr3, 0, "core 3 runs the program");
    let away = new_dir(0, 0x8_0000_0000);
    assert_ne!(ctx::switch(3, away).cr3, 0, "then moves on, and keeps the dead one warm");
    assert_eq!(ctx::held_ids(3).iter().filter(|&&i| i != 0).count(), 2, "two cached contexts");
    assert_ne!(ctx::switch(1, dir).cr3, 0, "core 1 runs the same program");
    ctx::retire(1, dir);
    assert_eq!(ctx::held_ids(3).iter().filter(|&&i| i != 0).count(), 1, "core 3's entry for a space nobody will run again is gone");
    assert_eq!(ctx::current(3), away, "and its claim is untouched, because a foreign hand moves no CR3");
    let warm = ctx::switch(3, away);
    assert!(warm.hit, "the context it was really caching is still warm");

    // The same drop on a release that is *deferred*, because the reason is the entry
    // and not the teardown. Core 5 runs the next program, core 1 drops the last
    // reference, and the release parks on core 5: core 3 loses its entry anyway, the
    // page keeps its root until core 5's drain, and the only core whose CR3 moved is
    // the one that asked for nothing.
    let late = new_dir(0, 0xa_0000_0000);
    assert_ne!(ctx::switch(3, late).cr3, 0, "core 3 runs it, then moves on");
    assert_ne!(ctx::switch(3, away).cr3, 0, "back onto the one it is really caching");
    assert_ne!(ctx::switch(5, late).cr3, 0, "core 5 is running it now");
    assert_ne!(ctx::switch(1, late).cr3, 0, "and core 1 is the last to hold it");
    ctx::retire(1, late);
    assert_eq!(ctx::held_ids(3).iter().filter(|&&i| i != 0).count(), 1, "core 3 cached it and lost it, deferred release or not");
    assert_eq!(ctx::current(5), late, "core 5 keeps its claim, because it is standing on the table");
    assert_eq!(ctx::parked_releases(5), 1, "and the release waits there, not here");
    assert_ne!(root_of_dir(late), 0, "the page is not torn down yet");
    ctx::drain_parked_here(5);
    assert_eq!(ctx::parked_releases(5), 0, "its own drain finds the release");
    assert_eq!(root_of_dir(late), 0, "step off first, teardown after");
    ctx::retire(3, away);
}

/// The interrupt log's sequence in six lines: a core takes the wake IPI while its
/// claim has moved on and its CR3 has not, and the root its silicon still answers to
/// is torn down by another core inside that window. What fails is not a user fetch -
/// the kernel text is still cached as global - it is the interrupt entry's own read
/// of the TSS through the loaded CR3, so the core takes the vector and dies before
/// the handler's first instruction, and a page fault inside that becomes a double
/// fault and a reset. `cur` is a promise about the *next* load, so it cannot answer
/// "is this table loaded anywhere"; the record of what was loaded can, and a release
/// that reads only the promise frees a root table out from under a live CR3.
#[test]
fn a_root_still_loaded_on_a_core_that_moved_on_is_not_free_to_take() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let d1 = new_dir(0, 0x4_0000_0000);
    let on = ctx::switch_and_load(3, d1);
    assert_ne!(on.cr3, 0, "core 3 runs a program");
    assert_eq!(ctx::loaded(3), d1, "the write happened and was reported");
    let r1 = root_of_dir(d1);
    assert_ne!(r1, 0, "and it had a root table of its own");
    // The switch onto the next program: the claim is published, and the CR3 write is
    // the caller's next act. An IPI taken between the two is the whole bug.
    let d2 = new_dir(0, 0x8_0000_0000);
    let onto = ctx::switch(3, d2);
    assert_ne!(onto.cr3, 0, "core 3 is on its way onto the next program");
    assert_eq!(ctx::loaded(3), d1, "and its silicon still holds the first one");
    // The first program's last reference goes on another core, right here.
    ctx::retire(1, d1);
    assert_eq!(ctx::parked(), 0, "core 3 still answers for that table, so nothing is released");
    assert_ne!(root_of_dir(d1), 0, "and the page is not torn down, so it can still be released later");
    let next = new_dir(0, 0x9_0000_0000);
    let built = ctx::switch_and_load(5, next);
    assert_ne!(built.cr3 & paging::FRAME, r1, "and the next program on a quiet core does not get that table");
    // The write lands, and now core 3 really has moved off it.
    ctx::note_loaded(3, d2);
    assert_eq!(ctx::loaded(3), d2, "reported like every other write");
    ctx::retire(3, d1);
    assert_eq!(ctx::parked(), 1, "and the release happens once the core is off it, so no frame was lost");
    ctx::retire(3, d2);
}

/// The same hole from the id ring instead of a retire: the wake's cold load wants the
/// id that the loaded entry holds, `take_id` clears that entry, and the stale rule
/// read the token mismatch as "nobody will load this table again". The core is about
/// to write CR3 over it, and until it does an interrupt walks through it.
#[test]
fn the_id_ring_does_not_take_the_root_a_core_is_standing_on() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let dir = new_dir(0, 0x4_0000_0000);
    let on = ctx::switch_and_load(3, dir);
    assert_ne!(on.cr3, 0, "one program on core 3");
    let root = root_of_dir(dir);
    assert_ne!(root, 0, "with a root of its own");
    // The space dies without a retire, as a last reference does, and the core is
    // woken for another program whose cold load is handed this very id.
    words_at(dir)[CFG.token_at] = 0;
    ctx::set_next_id(3, on.pcid);
    let away = new_dir(0, 0x8_0000_0000);
    let off = ctx::switch(3, away);
    assert_ne!(off.cr3, 0, "and it is on its way onto another program");
    assert_eq!(ctx::parked(), 0, "the frame is not in the ring while its own core stands on it");
    let next = new_dir(0, 0x9_0000_0000);
    let built = ctx::switch_and_load(5, next);
    assert_ne!(built.cr3 & paging::FRAME, root, "and it is not the next program's root either, while that is true");
    ctx::note_loaded(3, away);
    assert_eq!(ctx::parked(), 1, "and it is in the ring once the write has moved core 3 off it");
    ctx::retire(3, away);
    ctx::retire(5, next);
}

/// The gate run's trace, in this engine's own words: a core runs a program, the last
/// reference goes on another core, and the core that ran it is idle and still sitting
/// on it. `task::clear_window` writes a bookkeeping slot, not a CR3, and the step off
/// can only happen on the core that owns it, so the release parks, the frame stays out
/// of the ring, and the next program on a quiet core cannot be given it. The frame
/// becomes available exactly when that core drains, whose step off moves the silicon
/// onto the kernel root *before* the teardown reads the page: that order is the whole
/// gate, and the failure without it is an interrupt entry on an idle core reading its
/// own TSS through a root table that is already somebody else's.
#[test]
fn the_root_an_idle_core_loaded_is_not_the_next_programs() {
    let _e = Engine::on();
    ctx::init(&CFG, 3, true);
    let dir = new_dir(0, 0x4_0000_0000);
    let on = ctx::switch_and_load(3, dir);
    assert_ne!(on.cr3, 0, "core 3 ran the program");
    assert_eq!(ctx::loaded(3), dir, "and its CR3 holds its root table");
    let r = root_of_dir(dir);
    assert_ne!(r, 0, "a root of its own");
    // The last reference goes on core 1. Nothing makes core 3 write a CR3 - it is
    // idle, and only it can - so nothing may take the table out from under it.
    ctx::retire(1, dir);
    assert_eq!(ctx::parked(), 0, "no release ran: the idle core still answers for that table");
    assert_eq!(ctx::loaded(3), dir, "and its silicon is unchanged, because only it can change it");
    assert_ne!(root_of_dir(dir), 0, "the page was not torn down either");
    let next = new_dir(0, 0x9_0000_0000);
    let built = ctx::switch_and_load(5, next);
    assert_ne!(built.cr3 & paging::FRAME, r, "so the next program is not handed the table an idle core is standing on");
    // The ask comes home to core 3, and its drain steps off before it tears down.
    assert_eq!(ctx::parked_releases(3), 1, "the release was parked on core 3, where it can be run");
    ctx::drain_parked_here(3);
    assert_eq!(ctx::loaded(3), 0, "the step off moved the silicon onto the kernel root");
    assert_eq!(root_of_dir(dir), 0, "and only then was the directory's record cleared");
    assert_eq!(ctx::parked(), 1, "the frame is in the ring now, which is the first moment it may be reused");
    let later = new_dir(0, 0xa_0000_0000);
    let recycled = ctx::switch_and_load(5, later);
    assert_eq!(recycled.cr3 & paging::FRAME, r, "and the next build takes it back off the ring, so no frame was lost on the way");
    ctx::retire(5, next);
    ctx::retire(5, later);
}

/// The core that is carrying out a parked release still holds the directory until
/// the release is over: `Mm::drop` on another core frees the directory page as soon
/// as `held_by` says nobody does, and the teardown reads the root's address out of
/// that page. Read from inside the teardown, through the hook that takes the frame
/// back, which is reached only when the ring of spare roots is full.
#[test]
fn a_directory_is_held_until_its_teardown_is_over() {
    let _e = Engine::on();
    let dir = new_dir(0, 0x4_0000_0000);
    assert_ne!(ctx::switch(3, dir).cr3, 0);
    let spare: Vec<u64> = (0..64).map(|_| new_dir(0, 0x8_0000_0000)).collect();
    for &d in &spare {
        assert_ne!(ctx::switch(0, d).cr3, 0);
    }
    ctx::switch(0, 0);
    for &d in &spare {
        ctx::retire(0, d);
    }
    assert_eq!(ctx::parked(), 64, "the ring is full, so the next root goes to the hook");
    assert!(ctx::eject(3, dir));
    WATCH_HELD.store(!0, Ordering::Relaxed);
    WATCH_DIR.store(dir, Ordering::Relaxed);
    ctx::switch(3, 0);
    WATCH_DIR.store(0, Ordering::Relaxed);
    assert_eq!(WATCH_HELD.load(Ordering::Relaxed), 1 << 3, "core 3 holds the page for as long as it works on it");
    assert_eq!(ctx::held_by(dir), 0, "and lets go when it is done");
}
