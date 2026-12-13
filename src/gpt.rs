//! Pure GUID Partition Table lookup: the LBA range of the partition the
//! UEFI loader booted from.
//!
//! The UEFI loader hands the kernel the boot partition in `BootInfo`:
//! the 1-based GPT partition number and the partition's unique GUID from
//! the hard-drive media device path (UEFI 2.10, 9.3.3 - for GPT the
//! signature field is the entry's unique partition GUID, not its type
//! GUID). Either may be absent (zero) when the firmware did not report
//! it. This module takes a GPT header and its entry array as plain
//! slices - no device, no allocation - validates them per the UEFI rules
//! (header signature, header CRC32 over HeaderSize bytes with the CRC
//! field zeroed, entry-array CRC32) and returns the matching partition's
//! LBA range.
//!
//! The device-side sibling is `fs::part` (scan, sniff, name decode);
//! this is the pure piece the storage step builds on. A table is one of
//! the primary pair (header at LBA 1) or the backup pair (header at the
//! last LBA); [`find_boot_partition`] parses whichever pair it is given,
//! and [`find_boot_partition_with_backup`] applies the UEFI recovery
//! rule: primary first, backup when the primary fails any check.
//!
//! Header field offsets are UEFI 2.10, table 5.5: MyLBA 0x18,
//! AlternateLBA 0x20, FirstUsableLBA 0x28, LastUsableLBA 0x30, disk
//! GUID 0x38, PartitionEntryLBA 0x48, NumberOfPartitionEntries 0x50,
//! SizeOfPartitionEntry 0x54, PartitionEntryArrayCRC32 0x58. Entry
//! fields: type GUID 0, unique GUID 16, first LBA 32, last LBA 40.

/// What the loader knows about the boot partition.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BootPartitionInfo {
    /// The 1-based GPT partition number from the boot device path;
    /// 0 when the firmware reported none.
    pub number: u32,
    /// The partition's unique GUID exactly as the device path stores it
    /// (the raw bytes at offset 16 of the GPT entry); all zeros when the
    /// firmware reported none.
    pub signature: [u8; 16],
}

impl BootPartitionInfo {
    /// Nothing known: the finder will not match.
    pub const UNKNOWN: Self = Self { number: 0, signature: [0; 16] };

    /// True when at least one of number and signature is known.
    #[must_use]
    pub fn known(&self) -> bool {
        self.number != 0 || self.signature != [0; 16]
    }
}

/// One partition of a GPT: the 1-based partition number and the LBA
/// range, `start` inclusive, `size` blocks long.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Partition {
    pub index: u32,
    pub start: u64,
    pub size: u64,
}

const HEADER_MIN: usize = 92;
/// The largest header the finder accepts; the spec allows any power of
/// two up to the logical block size, and 512 covers every real header.
const HEADER_MAX: usize = 512;
const ENTRY_MIN: usize = 128;
/// Bound on the entry count: 128 is the norm, and this caps the array
/// the CRC would run over without any allocation.
const MAX_ENTRIES: usize = 4096;

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// CRC-32 (reflected, polynomial 0xEDB88320), the checksum GPT uses.
/// `fs::part` has the same table; it lives behind a block device there,
/// so the pure finder keeps its own copy rather than depend on it.
/// Public so the host tests can build valid tables.
pub fn crc32(b: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &x in b {
        crc ^= x as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    !crc
}

/// Parse one GPT table - a header and its entry array, primary or
/// backup - and return the boot partition it describes.
///
/// Both CRCs must verify, the entry array must be fully present, and the
/// matched partition must sit inside the header's usable range. When the
/// signature is known it identifies the partition (the GUID wins over
/// the number, which firmware can report stale); otherwise the number
/// picks the entry. Returns `None` on any failure.
#[must_use]
pub fn find_boot_partition(
    gpt_header: &[u8],
    entries: &[u8],
    boot: &BootPartitionInfo,
) -> Option<Partition> {
    if !boot.known() {
        return None;
    }
    if gpt_header.len() < HEADER_MIN || &gpt_header[..8] != b"EFI PART" {
        return None;
    }
    let hsize = le32(gpt_header, 12) as usize;
    if !(HEADER_MIN..=HEADER_MAX).contains(&hsize) || hsize > gpt_header.len() {
        return None;
    }
    // Header CRC over HeaderSize bytes with the CRC field itself zeroed.
    let stored = le32(gpt_header, 16);
    let mut head = [0u8; HEADER_MAX];
    head[..hsize].copy_from_slice(&gpt_header[..hsize]);
    head[16..20].copy_from_slice(&[0; 4]);
    if crc32(&head[..hsize]) != stored {
        return None;
    }
    let first_usable = le64(gpt_header, 40);
    let last_usable = le64(gpt_header, 48);
    let count = le32(gpt_header, 80) as usize;
    let esize = le32(gpt_header, 84) as usize;
    let ecrc = le32(gpt_header, 88);
    if count == 0 || count > MAX_ENTRIES || esize < ENTRY_MIN || esize & (esize - 1) != 0 {
        return None;
    }
    let bytes = count.checked_mul(esize)?;
    if bytes > entries.len() {
        return None;
    }
    if crc32(&entries[..bytes]) != ecrc {
        return None;
    }
    let mut by_guid: Option<(usize, &[u8])> = None;
    let mut by_number: Option<(usize, &[u8])> = None;
    for (i, e) in entries[..bytes].chunks_exact(esize).enumerate() {
        if e[..16] == [0u8; 16] {
            continue; // unused slot
        }
        if by_guid.is_none() && boot.signature != [0; 16] && e[16..32] == boot.signature {
            by_guid = Some((i, e));
        }
        if by_number.is_none() && boot.number >= 1 && i + 1 == boot.number as usize {
            by_number = Some((i, e));
        }
    }
    let (index, e) = by_guid.or(by_number)?;
    let (first, last) = (le64(e, 32), le64(e, 40));
    if first < first_usable || last > last_usable || last < first {
        return None;
    }
    Some(Partition { index: index as u32 + 1, start: first, size: last - first + 1 })
}

/// The primary table first, the backup when the primary fails any check
/// (UEFI recovery rule): `primary_header`/`primary_entries` are the pair
/// at LBA 1, `backup_header`/`backup_entries` the pair at the last LBA.
#[must_use]
pub fn find_boot_partition_with_backup(
    primary_header: &[u8],
    primary_entries: &[u8],
    backup_header: &[u8],
    backup_entries: &[u8],
    boot: &BootPartitionInfo,
) -> Option<Partition> {
    find_boot_partition(primary_header, primary_entries, boot)
        .or_else(|| find_boot_partition(backup_header, backup_entries, boot))
}