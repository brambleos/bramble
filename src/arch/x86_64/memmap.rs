// Reader for the UEFI memory map the loader hands over. It turns the descriptors
// into a short, sorted, merged list of ranges the kernel allocator may take its
// memory from, and reports the rest separately.
//
// Interface only from the UEFI specification: EFI_MEMORY_DESCRIPTOR is version 1
// (40 bytes); the descriptor size the firmware reports may be larger, so records
// are read at that stride and anything past the version 1 fields is ignored.

pub const PAGE_SHIFT: u32 = 12;
pub const PAGE_SIZE: u64 = 1 << PAGE_SHIFT;
pub const DESC_SIZE: usize = 40;
pub const MAX_RANGES: usize = 128;

/// Nothing below this is offered to the allocator: address 0 has to stay empty
/// and the firmware leaves debris in the first megabyte.
pub const KEEP_LOW: u64 = 1 << 20;

// EFI_MEMORY_DESCRIPTOR types.
pub const T_RESERVED: u32 = 0;
pub const T_LOADER_CODE: u32 = 1;
pub const T_LOADER_DATA: u32 = 2;
pub const T_BS_CODE: u32 = 3;
pub const T_BS_DATA: u32 = 4;
pub const T_RT_CODE: u32 = 5;
pub const T_RT_DATA: u32 = 6;
pub const T_CONVENTIONAL: u32 = 7;
pub const T_UNUSABLE: u32 = 8;
pub const T_ACPI_RECLAIM: u32 = 9;
pub const T_ACPI_NVS: u32 = 10;
pub const T_MMIO: u32 = 11;
pub const T_MMIO_PORT: u32 = 12;
pub const T_PAL: u32 = 13;
pub const T_PMEM: u32 = 14;
pub const T_UNACCEPTED: u32 = 15;

// The memory types the loader marks its own allocations with.
pub const T_KERNEL: u32 = 0x8000_0001;
pub const T_INITRD: u32 = 0x8000_0002;
pub const T_BOOTINFO: u32 = 0x8000_0003;

// Cacheability and protection attributes of a descriptor.
pub const A_UC: u64 = 1 << 0;
pub const A_WC: u64 = 1 << 1;
pub const A_WT: u64 = 1 << 2;
pub const A_WB: u64 = 1 << 3;
pub const A_RUNTIME: u64 = 1 << 4;
pub const A_RO: u64 = 1 << 6;
pub const A_XP: u64 = 1 << 7;
pub const A_NV: u64 = 1 << 8;

/// What a memory type means to us.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    /// Conventional, boot services and loader code or data: ours to allocate.
    Free,
    /// ACPI reclaim tables, kept until they have been read.
    Acpi,
    /// ACPI NVS, firmware memory we must not touch.
    Nvs,
    /// Runtime services code or data, still the firmware's.
    Runtime,
    /// Reserved or platform code: memory, but not ours.
    Reserved,
    /// Memory mapped I/O or port space.
    Mmio,
    /// Persistent memory, not usable as RAM.
    Persistent,
    /// Unusable as reported by the firmware.
    Unusable,
    /// The kernel image, the initrd or the BootInfo block.
    Loader,
    /// Anything else, including OS-defined types we do not know.
    Unknown,
}

pub fn use_of(kind: u32) -> Use {
    match kind {
        T_CONVENTIONAL | T_BS_CODE | T_BS_DATA | T_LOADER_CODE | T_LOADER_DATA => Use::Free,
        T_ACPI_RECLAIM => Use::Acpi,
        T_ACPI_NVS => Use::Nvs,
        T_RT_CODE | T_RT_DATA => Use::Runtime,
        T_MMIO | T_MMIO_PORT => Use::Mmio,
        T_PMEM => Use::Persistent,
        T_UNUSABLE => Use::Unusable,
        T_RESERVED | T_PAL => Use::Reserved,
        T_KERNEL | T_INITRD | T_BOOTINFO => Use::Loader,
        _ => Use::Unknown,
    }
}

/// Real memory, whether or not we may use it: everything that is not a device
/// window, firmware-declared junk, persistent memory or a type we do not know.
pub fn is_ram(kind: u32) -> bool {
    !matches!(use_of(kind), Use::Mmio | Use::Persistent | Use::Unusable | Use::Unknown)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Range {
    pub start: u64,
    pub end: u64,
}

impl Range {
    pub const EMPTY: Range = Range { start: 0, end: 0 };

    pub const fn len(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// One EFI_MEMORY_DESCRIPTOR, read at whatever stride the firmware reported.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Desc {
    pub kind: u32,
    pub phys: u64,
    pub virt: u64,
    pub pages: u64,
    pub attr: u64,
    pub use_of: Use,
}

impl Desc {
    /// Address one past the descriptor, or None when the record is damaged.
    pub const fn end(self) -> Option<u64> {
        match self.pages.checked_mul(PAGE_SIZE) {
            Some(bytes) => match bytes.checked_add(self.phys) {
                Some(end) if end > self.phys => Some(end),
                _ => None,
            },
            None => None,
        }
    }

    pub const fn range(self) -> Option<Range> {
        match self.end() {
            Some(end) => Some(Range { start: self.phys, end }),
            None => None,
        }
    }
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn le64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// Iterator over the descriptors of a memory map, `stride` bytes each. A map
/// whose length is not a whole number of descriptors, or a stride smaller than
/// the version 1 descriptor, yields nothing at all.
pub struct Descs<'a> {
    bytes: &'a [u8],
    at: usize,
    stride: usize,
}

pub fn descriptors(bytes: &[u8], stride: usize) -> Descs<'_> {
    let ok = (DESC_SIZE..=4096).contains(&stride) && !bytes.is_empty() && bytes.len().is_multiple_of(stride);
    Descs { bytes: if ok { bytes } else { &[] }, at: 0, stride: if ok { stride } else { DESC_SIZE } }
}

impl Iterator for Descs<'_> {
    type Item = Desc;

    fn next(&mut self) -> Option<Desc> {
        while self.at < self.bytes.len() {
            let b = &self.bytes[self.at..self.at + self.stride];
            self.at += self.stride;
            let kind = match le32(b, 0) {
                Some(k) => k,
                None => continue,
            };
            let fields = (le64(b, 8), le64(b, 16), le64(b, 24), le64(b, 32));
            let (Some(phys), Some(virt), Some(pages), Some(attr)) = fields else {
                continue;
            };
            let d = Desc { kind, phys, virt, pages, attr, use_of: use_of(kind) };
            // Skip records that make no sense rather than trusting them.
            if d.range().is_some() {
                return Some(d);
            }
        }
        None
    }
}

/// A sorted, merged list of ranges with a fixed capacity. A range that overlaps
/// or touches one already in the list is joined with it on the way in, so the
/// list stays short. When it is full the new range is dropped and `truncated`
/// says so; nothing panics.
#[derive(Clone)]
pub struct Ranges {
    items: [Range; MAX_RANGES],
    len: usize,
    pub truncated: bool,
}

/// Iterator over the ranges of a `Ranges`, in address order.
pub struct Iter<'a> {
    r: &'a Ranges,
    at: usize,
}

impl Iterator for Iter<'_> {
    type Item = Range;

    fn next(&mut self) -> Option<Range> {
        let r = self.r.get(self.at);
        self.at += 1;
        r
    }
}

impl Ranges {
    pub const fn new() -> Self {
        Ranges { items: [Range::EMPTY; MAX_RANGES], len: 0, truncated: false }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn get(&self, i: usize) -> Option<Range> {
        match i < self.len {
            true => Some(self.items[i]),
            false => None,
        }
    }

    pub fn iter(&self) -> Iter<'_> {
        Iter { r: self, at: 0 }
    }

    pub fn total(&self) -> u64 {
        self.iter().fold(0u64, |t, r| t.saturating_add(r.len()))
    }

    pub fn largest(&self) -> u64 {
        self.iter().fold(0u64, |t, r| t.max(r.len()))
    }

    /// Copy the ranges out as (start, end) pairs for callers that take plain
    /// tuples, such as the page tables. Returns how many fitted.
    pub fn flatten(&self, out: &mut [(u64, u64)]) -> usize {
        let n = self.len.min(out.len());
        for (o, r) in out[..n].iter_mut().zip(self.iter()) {
            *o = (r.start, r.end);
        }
        n
    }

    /// Add a range, joining it with any it touches.
    pub fn add(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut i = 0;
        while i < self.len && self.items[i].end < start {
            i += 1;
        }
        if i == self.len || self.items[i].start > end {
            if self.len == MAX_RANGES {
                self.truncated = true;
                return;
            }
            self.shift_up(i);
            self.items[i] = Range { start, end };
            return;
        }
        let (mut s, mut e) = (start.min(self.items[i].start), end.max(self.items[i].end));
        let mut j = i + 1;
        while j < self.len && self.items[j].start <= e {
            s = s.min(self.items[j].start);
            e = e.max(self.items[j].end);
            j += 1;
        }
        self.items[i] = Range { start: s, end: e };
        while j > i + 1 {
            self.shift_down(i + 1);
            j -= 1;
        }
    }

    /// Take a range out of every one we hold, splitting as needed.
    pub fn exclude(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut i = 0;
        while i < self.len {
            let r = self.items[i];
            if end <= r.start {
                break;
            }
            if start < r.end {
                let (head, tail) = (r.start < start, end < r.end);
                if head && tail {
                    if self.len == MAX_RANGES {
                        self.truncated = true;
                        self.items[i] = Range { start: r.start, end: start };
                        i += 1;
                        continue;
                    }
                    self.shift_up(i + 1);
                    self.items[i] = Range { start: r.start, end: start };
                    self.items[i + 1] = Range { start: end, end: r.end };
                    i += 2;
                    continue;
                }
                if !head && !tail {
                    self.shift_down(i);
                    continue;
                }
                self.items[i] = if head {
                    Range { start: r.start, end: start }
                } else {
                    Range { start: end, end: r.end }
                };
            }
            i += 1;
        }
    }

    pub fn clear(&mut self) {
        self.items = [Range::EMPTY; MAX_RANGES];
        self.len = 0;
        self.truncated = false;
    }

    /// Make room at index `from`, growing the list by one.
    fn shift_up(&mut self, from: usize) {
        let mut i = self.len;
        while i > from {
            self.items[i] = self.items[i - 1];
            i -= 1;
        }
        self.len += 1;
    }

    /// Drop index `at`, shrinking the list by one.
    fn shift_down(&mut self, at: usize) {
        let mut i = at;
        while i + 1 < self.len {
            self.items[i] = self.items[i + 1];
            i += 1;
        }
        self.items[self.len - 1] = Range::EMPTY;
        self.len -= 1;
    }
}

/// The memory map as the kernel wants it.
#[derive(Clone)]
pub struct MemoryMap {
    /// Ranges the allocator may have, page aligned and above the first megabyte.
    pub free: Ranges,
    /// ACPI reclaim tables, to read before their ranges are handed out.
    pub acpi: Ranges,
    /// Device windows, for the page tables and the drivers that claim them.
    pub mmio: Ranges,
    /// Bytes in `free`.
    pub total_usable: u64,
    /// Highest address of any real memory in the map.
    pub ram_top: u64,
    /// Set when a range would not have fitted.
    pub truncated: bool,
}

impl MemoryMap {
    pub const fn new() -> Self {
        MemoryMap {
            free: Ranges::new(),
            acpi: Ranges::new(),
            mmio: Ranges::new(),
            total_usable: 0,
            ram_top: 0,
            truncated: false,
        }
    }

    /// Walk the descriptors and sort them into the lists we keep. The loader's
    /// own allocations are cut out of the free list, because UEFI reports the
    /// memory around them as ordinary free memory.
    pub fn parse(bytes: &[u8], stride: usize) -> Self {
        let mut m = Self::new();
        let mut ours = Ranges::new();
        for d in descriptors(bytes, stride) {
            let Some(r) = d.range() else { continue };
            if is_ram(d.kind) && r.end > m.ram_top {
                m.ram_top = r.end;
            }
            match d.use_of {
                Use::Free => {
                    let start = r.start.next_multiple_of(PAGE_SIZE).max(KEEP_LOW);
                    let end = r.end & !(PAGE_SIZE - 1);
                    if start < end {
                        m.free.add(start, end);
                    }
                }
                Use::Acpi => m.acpi.add(r.start, r.end),
                Use::Mmio => m.mmio.add(r.start, r.end),
                Use::Loader => ours.add(r.start, r.end),
                _ => {}
            }
        }
        for i in 0..ours.len() {
            if let Some(r) = ours.get(i) {
                m.free.exclude(r.start, r.end);
            }
        }
        m.total_usable = m.free.total();
        m.truncated = m.free.truncated || m.acpi.truncated || m.mmio.truncated || ours.truncated;
        m
    }

    /// Drop a range the loader pointed at that the map still offers us, such as
    /// the kernel image when its descriptor was left as conventional memory.
    pub fn exclude(&mut self, start: u64, end: u64) {
        self.free.exclude(start, end);
        self.total_usable = self.free.total();
        self.truncated = self.free.truncated;
    }

    /// Free RAM in one flat list, for the page tables. Returns how many fitted.
    pub fn ram_ranges(&self, out: &mut [(u64, u64)]) -> usize {
        self.free.flatten(out)
    }
}
