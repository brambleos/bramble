//! The saved volume on the Wyse.
//!
//! On the Pi the system volume is the SD card: the SD driver publishes the
//! card with `block::add_system` and the VFS attaches it on that flag.
//! The Wyse has no SD card; its boot stick is a USB block device, and the
//! volume to save into is the partition the firmware started from.
//!
//! Two ways to know which partition that is:
//!
//! 1. The firmware's record. The UEFI loader writes the boot partition to
//!    `BootInfo` (`boot_part_kind`, `boot_part_number`,
//!    `boot_part_start_lba`, `boot_part_size_lba`, `boot_part_signature`)
//!    and whoever holds it hands it to [`set`] before the first block
//!    device arrives; the match is then by exact LBA range (and, for GPT
//!    tables, by the partition's number and its own GUID).
//! 2. Derivation, when no record is in reach: `BootInfo` is a parameter
//!    of `entry_main` and nothing stores it yet, so the boot (the
//!    `vfs::after_ready` slot, called from `devices::after_ready`) lets
//!    the VFS work it out the way the loader did. The loader's default
//!    boot path is `EFI/BOOT/BOOTX64.EFI`, which the UEFI spec puts in the
//!    EFI System partition, so a GPT stick's ESP is the boot volume; an
//!    MBR stick has no type table and its first FAT partition is what
//!    firmware reads. Non-removable devices are never claimed this way.
//!
//! Either way the device carrying that partition becomes the system
//! volume, mounted read-write when writable, and everything after the
//! mount (`bramble/`, accounts, the BFS store, homes) is the same code as
//! the Pi's.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::fs::part;

/// The UEFI BootInfo partition kinds: PART_NONE, PART_MBR, PART_GPT.
pub const KIND_NONE: u32 = 0;
pub const KIND_MBR: u32 = 1;
pub const KIND_GPT: u32 = 2;

const UNKNOWN: u64 = u64::MAX;

static KIND: AtomicU32 = AtomicU32::new(KIND_NONE);
static NUMBER: AtomicU32 = AtomicU32::new(0);
static START: AtomicU64 = AtomicU64::new(UNKNOWN);
static SIZE: AtomicU64 = AtomicU64::new(0);
static GUID_HI: AtomicU64 = AtomicU64::new(0);
static GUID_LO: AtomicU64 = AtomicU64::new(0);

/// Hand the firmware's boot-partition record here, before the first block
/// device arrives.
pub fn set(kind: u32, number: u32, start_lba: u64, size_lba: u64, guid: &[u8; 16]) {
    KIND.store(kind, Ordering::Release);
    NUMBER.store(number, Ordering::Release);
    START.store(start_lba, Ordering::Release);
    SIZE.store(size_lba, Ordering::Release);
    let hi = u64::from_le_bytes(guid[..8].try_into().expect("8 bytes"));
    let lo = u64::from_le_bytes(guid[8..].try_into().expect("8 bytes"));
    GUID_HI.store(hi, Ordering::Release);
    GUID_LO.store(lo, Ordering::Release);
}

/// The boot partition is recorded: a device carrying a partition of that
/// range is the saved volume.
pub fn known() -> bool {
    KIND.load(Ordering::Acquire) != KIND_NONE && START.load(Ordering::Acquire) != UNKNOWN
}

/// The LBA range of the boot partition on its device.
pub fn range() -> (u64, u64) {
    (START.load(Ordering::Acquire), SIZE.load(Ordering::Acquire))
}

/// The record's partition kind: `KIND_NONE`, `KIND_MBR` or `KIND_GPT`.
pub fn kind() -> u32 {
    KIND.load(Ordering::Acquire)
}

/// The record's partition number: the GPT entry number, or the MBR table
/// slot the firmware's device path named.
pub fn number() -> u32 {
    NUMBER.load(Ordering::Acquire)
}

/// The boot partition among a device's scanned partitions. The stick
/// carries the GPT table the loader read, so its ranges line up one to
/// one with the device's LBAs. The partition number is a further check
/// for GPT tables, where the scanned index is the GPT number; MBR
/// firmware numbers table entries, which the scanner does not, so the
/// match there is by range only.
pub fn match_partition(parts: &[part::Partition]) -> Option<usize> {
    if !known() {
        return None;
    }
    let (start, size) = range();
    let number = NUMBER.load(Ordering::Acquire);
    let gpt = KIND.load(Ordering::Acquire) == KIND_GPT;
    let mut guid = [0u8; 16];
    guid[..8].copy_from_slice(&GUID_HI.load(Ordering::Acquire).to_le_bytes());
    guid[8..].copy_from_slice(&GUID_LO.load(Ordering::Acquire).to_le_bytes());
    // Two disks of one size have the same range and number, so with a GPT the
    // partition's own GUID decides. A record without one leaves it at that.
    let same = |p: &part::Partition| !gpt || (p.index == number && (guid == [0; 16] || p.guid == guid));
    parts.iter().position(|p| p.start == start && p.blocks == size && same(p))
}
