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
    drop(m);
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
    drop(u);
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
    // Nothing in the tree sets CR4.PGE, so an entry asking to be global must
    // come out without the bit: the entry would otherwise claim a property
    // the core ignores, and flush_context's CR3 reload would be believed to
    // leave it standing when the reload in fact takes it.
    assert!(!paging::global_pages_enabled(), "no caller turns PGE on in this tree");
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
