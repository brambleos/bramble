// ELF64 (ET_EXEC x86_64) loading and the firmware archive, per the UEFI
// handoff: each PT_LOAD goes to p_paddr in memory type MEM_KERNEL.


use crate::efi::*;

pub const PT_LOAD: u32 = 1;
pub const ET_EXEC: u16 = 2;
pub const EM_X86_64: u16 = 0x3e;

pub struct Kernel {
    pub entry: u64,
    pub start: u64,
    pub end: u64,
    pub segs: [Seg; 8],
    pub nsegs: usize,
}

// One PT_LOAD: where it goes, and where it sits in the file buffer. The
// bytes are copied after ExitBootServices: the kernel's fixed link base can
// land on live boot-services code (OVMF keeps code at 0x900000..0x1780000),
// and those pages only become ours when the firmware is done with them.
#[derive(Clone, Copy)]
pub struct Seg {
    pub paddr: u64,
    pub off: usize,
    pub filesz: usize,
    pub memsz: usize,
}

pub enum LoadErr {
    Bad(&'static str),
    Range { start: u64, end: u64, kind: u32 },
}

const fn page_down(x: u64) -> u64 {
    x & !0xfff
}

const fn page_up(x: u64) -> u64 {
    (x + 0xfff) & !0xfff
}

fn rd16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn rd64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

// The firmware hands descriptors at whatever stride it chose (40 on OVMF,
// 48 with attributes). Read them one at a time instead of pretending they
// are a slice of the Rust struct.
pub struct EfiMap {
    pub ptr: *const u8,
    pub size: usize,
    pub stride: usize,
}

impl EfiMap {
    pub fn len(&self) -> usize {
        self.size / self.stride
    }

    pub fn desc(&self, i: usize) -> MemoryDescriptor {
        unsafe {
            core::ptr::read_unaligned(self.ptr.add(i * self.stride) as *const MemoryDescriptor)
        }
    }
}

// A range is free when every overlapping descriptor is conventional or boot
// services memory: those become usable once ExitBootServices returns.
fn range_free(map: &EfiMap, start: u64, end: u64) -> Result<(), (u64, u64, u32)> {
    for i in 0..map.len() {
        let d = map.desc(i);
        let ds = d.physical_start;
        let de = ds + d.number_of_pages * 0x1000;
        if ds < end && de > start {
            match d.kind {
                MEM_CONVENTIONAL | MEM_BOOT_SERVICES_CODE | MEM_BOOT_SERVICES_DATA => {}
                _ => return Err((ds, de, d.kind)),
            }
        }
    }
    Ok(())
}

pub fn load_kernel(img: &[u8], map: &EfiMap) -> Result<Kernel, LoadErr> {
    if img.len() < 64 || img[0..4] != [0x7f, b'E', b'L', b'F'] {
        return Err(LoadErr::Bad("not an ELF file"));
    }
    if img[4] != 2 || img[5] != 1 {
        return Err(LoadErr::Bad("not ELF64 little-endian"));
    }
    if rd16(img, 0x12) != EM_X86_64 {
        return Err(LoadErr::Bad("not x86_64"));
    }
    if rd16(img, 0x10) != ET_EXEC {
        return Err(LoadErr::Bad("not ET_EXEC"));
    }
    let phoff = rd64(img, 0x20) as usize;
    let phentsize = rd16(img, 0x36) as usize;
    let phnum = rd16(img, 0x38) as usize;
    if phentsize < 56 || phoff + phnum * phentsize > img.len() {
        return Err(LoadErr::Bad("bad program header table"));
    }

    let mut start = u64::MAX;
    let mut end = 0;
    let mut loaded = 0;
    let mut segs = [Seg { paddr: 0, off: 0, filesz: 0, memsz: 0 }; 8];
    for i in 0..phnum {
        let p = &img[phoff + i * phentsize..];
        if rd32(p, 0) != PT_LOAD {
            continue;
        }
        let paddr = rd64(p, 24);
        let filesz = rd64(p, 32) as usize;
        let memsz = rd64(p, 40) as usize;
        if memsz == 0 {
            continue;
        }
        let off = rd64(p, 8) as usize;
        if off + filesz > img.len() {
            return Err(LoadErr::Bad("segment outside file"));
        }
        let base = page_down(paddr);
        let top = page_up(paddr + memsz as u64);
        range_free(map, base, top).map_err(|(s, e, k)| LoadErr::Range { start: s, end: e, kind: k })?;
        if loaded == segs.len() {
            return Err(LoadErr::Bad("too many PT_LOAD segments"));
        }
        segs[loaded] = Seg { paddr, off, filesz, memsz };
        if base < start {
            start = base;
        }
        if top > end {
            end = top;
        }
        loaded += 1;
    }
    if loaded == 0 {
        return Err(LoadErr::Bad("no PT_LOAD segments"));
    }
    Ok(Kernel { entry: rd64(img, 0x18), start, end, segs, nsegs: loaded })
}

// Fence the kernel's link range: allocate every conventional page in
// [start, end) at its own address, so no later allocation can land there.
// `range_free` proves the range is free when it is checked; the firmware
// archive, BootInfo, the kernel's stack and the final memory map are all
// allocated after that, and on firmware that allocates low (a real Dell,
// unlike OVMF) one of them can land in the range - where the kernel copy
// after ExitBootServices then overwrites it. Boot-services pages in the range
// are skipped: the firmware holds them until ExitBootServices, so nothing new
// lands there either. A page that is no longer free is skipped too; the
// handoff check before ExitBootServices catches any buffer that still overlaps.
// Returns the number of pages fenced. Cost: one allocation per free run in a
// 7 MiB window, once per boot.
pub fn fence_range(map: &EfiMap, bs: &BootServices, start: u64, end: u64) -> usize {
    let (start, end) = (page_down(start), page_up(end));
    let mut fenced = 0;
    for i in 0..map.len() {
        let d = map.desc(i);
        if d.kind != MEM_CONVENTIONAL {
            continue;
        }
        let ds = d.physical_start;
        let de = ds + d.number_of_pages * 0x1000;
        let (s, e) = (ds.max(start), de.min(end));
        if s >= e {
            continue;
        }
        let mut addr = s;
        let pages = ((e - s) / 0x1000) as usize;
        let status = unsafe { (bs.allocate_pages)(ALLOCATE_ADDRESS, MEM_LOADER_DATA, pages, &mut addr) };
        if status == STATUS_SUCCESS {
            fenced += pages;
        }
    }
    fenced
}

// Whether [at, at + len) touches [start, end).
pub const fn overlaps(at: u64, len: u64, start: u64, end: u64) -> bool {
    len != 0 && at < end && at + len > start
}

// Copy the firmware archive into page-aligned memory of type MEM_INITRD.
pub fn load_cpio(data: &[u8], bs: &BootServices) -> Result<(u64, u64), usize> {
    let pages = data.len().div_ceil(0x1000);
    let mut addr = 0u64;
    let status = unsafe { (bs.allocate_pages)(ALLOCATE_ANY_PAGES, MEM_LOADER_DATA, pages, &mut addr) };
    if status != STATUS_SUCCESS {
        return Err(status);
    }
    unsafe {
        core::ptr::copy_nonoverlapping(data.as_ptr(), addr as *mut u8, data.len());
    }
    Ok((addr, data.len() as u64))
}
