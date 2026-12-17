//! The proof that the erase refuses each case it must. The verdict is one pure
//! function of the disk's facts, so every refusal is tested against the facts
//! alone: the start volume, a disk the system uses for swap, a write-protected
//! disk, a disk with an open file, and a wrong or since-stale token. A disk
//! with none of those facts is the one that is offered.

use crate::layout;
use crate::verdict::{DiskFacts, Refusal, erase_refusal, token_matches};

fn a_gigabyte() -> u64 {
    1 << 21
}

/// A disk with none of the refusal facts: 512-byte blocks, writable, not the
/// start volume, no swap, no held reader, a comfortable size.
fn clean(blocks: u64) -> DiskFacts {
    DiskFacts { block_size: 512, read_only: false, boot: false, swap: false, held: None, open: None, blocks }
}

#[test]
fn a_clean_disk_is_offered() {
    assert_eq!(erase_refusal(&clean(a_gigabyte())), None);
}

#[test]
fn the_start_volume_is_refused() {
    let mut f = clean(a_gigabyte());
    f.boot = true;
    assert_eq!(erase_refusal(&f), Some(Refusal::BootVolume));
}

#[test]
fn a_disk_with_swap_is_refused() {
    let mut f = clean(a_gigabyte());
    f.swap = true;
    assert_eq!(erase_refusal(&f), Some(Refusal::Swap));
}

#[test]
fn a_write_protected_disk_is_refused() {
    let mut f = clean(a_gigabyte());
    f.read_only = true;
    assert_eq!(erase_refusal(&f), Some(Refusal::ReadOnly));
}

#[test]
fn a_disk_the_system_lives_on_is_refused() {
    let mut f = clean(a_gigabyte());
    f.held = Some(String::from("/"));
    f.open = Some(String::from("/Library/x"));
    assert_eq!(erase_refusal(&f), Some(Refusal::Mounted("/".into())));
}

#[test]
fn a_disk_with_an_open_file_is_refused() {
    let mut f = clean(a_gigabyte());
    f.open = Some(String::from("/Volumes/Photos/a.jpg"));
    assert_eq!(erase_refusal(&f), Some(Refusal::OpenFile("/Volumes/Photos/a.jpg".into())));
}

#[test]
fn a_volume_name_is_what_fat_can_hold() {
    assert_eq!(layout::volume_name(" data-1 ").as_deref(), Some("DATA-1"));
    for bad in ["", "twelve-chars", "a b", "a.b", "caf\u{e9}"] {
        assert_eq!(layout::volume_name(bad), None, "{bad}");
    }
}

/// The order is deliberate and each earlier fact wins over the later ones:
/// write-protection over the start volume, the start volume over swap and a
/// held reader, and swap over a held reader.
#[test]
fn the_checks_run_in_a_fixed_order() {
    let mut f = clean(a_gigabyte());
    f.read_only = true;
    f.boot = true;
    assert_eq!(erase_refusal(&f), Some(Refusal::ReadOnly));

    let mut f = clean(a_gigabyte());
    f.boot = true;
    f.swap = true;
    f.held = Some(String::from("/Volumes/x"));
    assert_eq!(erase_refusal(&f), Some(Refusal::BootVolume));

    let mut f = clean(a_gigabyte());
    f.swap = true;
    f.held = Some(String::from("/Volumes/x"));
    assert_eq!(erase_refusal(&f), Some(Refusal::Swap));
}

/// A confirmation names a disk by a digest of its id, model, block size and
/// size. The matching token is accepted; one for another disk, or a stale one
/// from a disk that has since changed, is refused.
#[test]
fn a_wrong_or_stale_token_is_refused() {
    assert!(token_matches("ab12", "ab12"));
    assert!(!token_matches("ab12", "ab13"));
    assert!(!token_matches("ab12", ""));
}

/// The size refuses in two ways, and both are worded for an erase: a disk at or
/// past the FAT32 sector limit, and one too small to hold a FAT32 at all.
#[test]
fn the_size_boundaries_are_refused() {
    let over = layout::FAT32_MAX_SECTORS + layout::TABLE_SECTORS + layout::PART_LBA;
    let f = clean(over);
    assert_eq!(erase_refusal(&f), Some(Refusal::FatLimit { got: over }));

    let f = clean(1 << 10); // 512 KiB, far short of the smallest FAT32
    match erase_refusal(&f) {
        Some(Refusal::TooSmall { erase, .. }) => assert!(erase, "worded for an erase, not an install"),
        other => panic!("expected TooSmall, got {other:?}"),
    }
}
