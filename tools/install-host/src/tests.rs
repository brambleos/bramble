//! The proof the erase writes a sound FAT32. The erase's own layout - the FAT,
//! the free-cluster count, the next-free hint, and the root cluster's bytes -
//! is checked at four sizes: the smallest a FAT32 takes, one gigabyte,
//! sixty-four gigabytes, and the largest the sector limit allows. The root
//! cluster is checked against a `0xFF` fill, the worst case for data an erase
//! should not leave behind. Finally `fsck_msdos` reads the partition the way a
//! machine would. Plain files only: never a device, never hdiutil or diskutil.

use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Command;

use crate::layout;

const EOC: u32 = 0x0FFF_FFF8;

/// The four sizes. The smallest a FAT32 holds, a gigabyte, sixty-four
/// gigabytes, and the boundary of the FAT32 sector limit - the largest an erase
/// will take.
fn sizes() -> Vec<u64> {
    let largest = layout::FAT32_MAX_SECTORS - 1 + layout::TABLE_SECTORS + layout::PART_LBA;
    vec![layout::erase_min_blocks(), 1 << 21, 64 << 21, largest]
}

fn build_vol(blocks: u64) -> layout::Volume {
    layout::erase_build(blocks, "DATA", [0x11; 16], [0x22; 16], 0, 0).expect("erase_build")
}

/// The in-memory invariants, which need no disk image at any size: the FAT
/// marks cluster 2 as a finished one-cluster chain, only the root is taken, and
/// the next free cluster is the first past it. This is the shape a fresh
/// volume must have before the first file is saved into it.
#[test]
fn the_fat_and_free_count_are_right_at_every_size() {
    for blocks in sizes() {
        let vol = build_vol(blocks);
        assert_eq!(vol.items[0].clusters, 1, "the root folder owns one whole cluster (blocks={blocks})");
        assert_eq!(vol.fat_value(2), EOC, "cluster 2 is a finished one-cluster chain (blocks={blocks})");
        assert_eq!(vol.free_clusters(), vol.clusters - 1, "exactly one cluster is taken (blocks={blocks})");
        assert_eq!(vol.next_free(), 3, "the first free cluster is 3 (blocks={blocks})");
    }
}

/// The bytes of the root cluster, written over a `0xFF` fill: a small buffer
/// stands in for the cluster at every size, so the two-terabyte case runs too.
/// The erase must leave the volume-label entry and zero the rest - a bare
/// `32`-byte folder would instead own zero clusters and the old bytes would
/// stay, so the first file saved would land on the root directory.
#[test]
fn the_erase_zeros_a_0xff_root_cluster() {
    for blocks in sizes() {
        let vol = build_vol(blocks);
        let cluster = (vol.spc * layout::SECTOR as u64) as usize;
        let mut buf = vec![0xFFu8; cluster];
        let job = vol.dir_job(0, false);
        vol.bytes_of(job, &mut buf);
        assert_eq!(buf.len(), cluster, "the job writes one whole cluster (blocks={blocks})");
        assert_eq!(buf[0], b'D', "the label entry starts with the volume's letter (blocks={blocks})");
        for (i, b) in buf.iter().enumerate().skip(32) {
            assert_eq!(*b, 0, "root-cluster byte {i} is not zero (blocks={blocks})");
        }
    }
}

/// A partition image holding only the volume's own metadata - the boot
/// sector, FsInfo, both FAT copies, and the root folder - written into a
/// sparse file, so even the largest allowed size costs only its metadata on
/// disk. `fsck_msdos -n` reads it and finds nothing wrong.
#[test]
fn fsck_accepts_the_erased_partition() {
    let fsck = std::env::var_os("FSCK").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/sbin/fsck_msdos"));
    if !fsck.exists() {
        eprintln!("{fsck:?} not present; skipping the fsck run");
        return;
    }
    for blocks in sizes() {
        let vol = build_vol(blocks);
        let part_sectors = vol.part_last - layout::PART_LBA + 1;
        let path = std::env::temp_dir().join(format!("install-host-part-{blocks}.img"));
        {
            let mut f = std::fs::File::create(&path).expect("create the partition image");
            f.set_len((part_sectors * layout::SECTOR as u64) as u64).expect("size it sparse");
            for job in vol.volume_jobs() {
                let offset = ((job.lba - layout::PART_LBA) * layout::SECTOR as u64) as u64;
                let mut buf = vec![0u8; (job.sectors * layout::SECTOR as u64) as usize];
                vol.bytes_of(job, &mut buf);
                f.seek(SeekFrom::Start(offset)).expect("seek");
                f.write_all(&buf).expect("write the job");
            }
        }
        let out = Command::new(&fsck).args(["-n", path.to_str().unwrap()]).output().expect("run fsck_msdos");
        let msg = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        // `fsck_msdos -n` exits 0 only when the volume is clean.
        assert_eq!(out.status.code(), Some(0), "fsck_msdos on a {blocks}-sector erase:\n{msg}");
        let _ = std::fs::remove_file(&path);
    }
}

/// The whole smallest disk, taken from a `0xFF` fill and run through every job
/// in the engine's order - the zeroing, the GPT, the volume metadata - then the
/// partition cut out and checked. The strongest end-to-end statement: an erase
/// of a disk that is nothing but old data leaves a sound volume.
#[test]
fn the_smallest_full_erase_is_sound_from_0xff() {
    let fsck = std::env::var_os("FSCK").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/sbin/fsck_msdos"));
    if !fsck.exists() {
        eprintln!("{fsck:?} not present; skipping the fsck run");
        return;
    }
    let blocks = layout::erase_min_blocks();
    let vol = build_vol(blocks);
    let mut img = vec![0xFFu8; (blocks * layout::SECTOR as u64) as usize];
    let apply = |job: &layout::Job, vol: &layout::Volume, img: &mut [u8]| {
        let start = (job.lba * layout::SECTOR as u64) as usize;
        let end = start + (job.sectors * layout::SECTOR as u64) as usize;
        let mut buf = vec![0u8; end - start];
        vol.bytes_of(*job, &mut buf);
        img[start..end].copy_from_slice(&buf);
    };
    for job in vol.erase_jobs(8192) {
        apply(&job, &vol, &mut img[..]);
    }
    for job in vol.table_jobs() {
        apply(&job, &vol, &mut img[..]);
    }
    for job in vol.volume_jobs() {
        apply(&job, &vol, &mut img[..]);
    }
    let part = {
        let start = (layout::PART_LBA * layout::SECTOR as u64) as usize;
        let end = ((vol.part_last + 1) * layout::SECTOR as u64) as usize;
        img[start..end].to_vec()
    };
    let path = std::env::temp_dir().join(format!("install-host-full-{blocks}.img"));
    std::fs::write(&path, &part).expect("write the partition image");
    let out = Command::new(&fsck).args(["-n", path.to_str().unwrap()]).output().expect("run fsck_msdos");
    let msg = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "fsck_msdos on the smallest full erase:\n{msg}");
    let _ = std::fs::remove_file(&path);
}
