//! Why a disk may not be erased or installed to, as a function of plain facts
//! that can be tested on the host.

use alloc::string::String;
use super::layout;

/// Why a disk cannot be written. Every one is checked again at the moment of
/// writing, from the disk as it is then, and not from what the caller saw.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Refusal {
    BootVolume,
    Removable,
    /// The system itself keeps files on it, at this path.
    Mounted(String),
    /// A program has this file on it open.
    OpenFile(String),
    Swap,
    ReadOnly,
    NoQueue,
    BlockSize(usize),
    /// Too small for what was asked; the flag says which, so the words are
    /// not an install's for an erase.
    TooSmall { need: u64, erase: bool },
    /// The payload is bigger than any volume this machine could write.
    NoRoom,
    /// An erase is FAT32 only, and FAT32's data area is 32-bit, so a disk at or
    /// past the limit cannot be erased to it. Install never raises this.
    FatLimit { got: u64 },
    Gone,
    NoSource(String),
    /// The volume the system files are on was held by another reader. Asking
    /// again is the whole remedy, so this is never a latched answer.
    Busy,
}

/// The facts a disk has as the erase sees them, in the order the checks run:
/// the block size, write-protection, the start volume, swap, a held reader, and
/// the size. The driver's queue ability is kept separate by the caller, which
/// checks it after the partitions have been read.
#[derive(Clone, Debug)]
pub struct DiskFacts {
    pub block_size: usize,
    pub read_only: bool,
    pub boot: bool,
    pub swap: bool,
    pub held: Option<String>,
    pub open: Option<String>,
    pub blocks: u64,
}

/// The refusal a disk with these facts earns, or `None` when it may be erased.
/// The order is deliberate: a wrong block size and write-protection come first;
/// then the start volume, before anything else that could wave a stick through;
/// then swap; then a reader that holds the disk; and last the size, which can
/// refuse in two ways, from either end of FAT32's range.
pub fn erase_refusal(f: &DiskFacts) -> Option<Refusal> {
    if f.block_size != layout::SECTOR {
        return Some(Refusal::BlockSize(f.block_size));
    }
    if f.read_only {
        return Some(Refusal::ReadOnly);
    }
    if f.boot {
        return Some(Refusal::BootVolume);
    }
    if f.swap {
        return Some(Refusal::Swap);
    }
    if let Some(path) = &f.held {
        return Some(Refusal::Mounted(path.clone()));
    }
    if let Some(path) = &f.open {
        return Some(Refusal::OpenFile(path.clone()));
    }
    let part_last = f.blocks.saturating_sub(layout::TABLE_SECTORS + 1);
    let part_sectors = part_last.saturating_sub(layout::PART_LBA).saturating_add(1);
    if part_sectors >= layout::FAT32_MAX_SECTORS {
        return Some(Refusal::FatLimit { got: f.blocks });
    }
    if !layout::erase_fits(f.blocks) {
        return Some(Refusal::TooSmall { need: layout::SECTOR as u64 * layout::erase_min_blocks(), erase: true });
    }
    None
}

/// Whether a confirmation was issued for exactly this disk. The token is a
/// digest of the disk's id, model, block size and size, salted with the boot
/// secret, so a wrong one - one for another disk, or a stale one from a disk
/// that has since changed - is refused.
pub fn token_matches(expected: &str, given: &str) -> bool {
    expected == given
}
