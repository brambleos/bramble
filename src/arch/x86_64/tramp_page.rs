//! The choice of the AP trampoline page, apart from ap.rs so the host tests
//! (tools/x86paging-host) can run it over synthetic UEFI maps. SIPI names its
//! start address as a page number below 1 MiB (an 8-bit vector, page << 12),
//! and the real-mode code needs the page to be RAM the firmware is not using
//! after ExitBootServices: conventional memory below the EBDA.

use super::memmap;

/// Lowest address considered: page 0 holds the real-mode IVT and BDA.
pub const LOW: u64 = 0x1000;
/// One past the highest address considered: 0x9F000 up is the EBDA and the
/// legacy video and ROM windows on PC firmware.
pub const HIGH: u64 = 0x9_F000;

/// Highest 4 KiB page of conventional memory in [`LOW`], [`HIGH`), if the map
/// has one. Unaligned descriptor edges are rounded inwards.
pub fn pick_page(bytes: &[u8], stride: usize) -> Option<u64> {
    let mut best: Option<u64> = None;
    for d in memmap::descriptors(bytes, stride) {
        if d.kind != memmap::T_CONVENTIONAL {
            continue;
        }
        let Some(r) = d.range() else { continue };
        let start = r.start.max(LOW).next_multiple_of(0x1000);
        let end = r.end.min(HIGH) & !0xFFF;
        if end > start && best.is_none_or(|b| end - 0x1000 > b) {
            best = Some(end - 0x1000);
        }
    }
    best
}
