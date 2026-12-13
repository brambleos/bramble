# The card store

Every folder kept on the SD card lives in BrambleFS inside one preallocated file on the boot partition, `bramble/system.bfs`. The first start makes it half the free space, at most 4092 MiB. When the card later has more room, for example after its files were copied onto a bigger card, the next start grows the store, much as macOS uses the whole disk.

| Part | Boards | State | Code |
|---|---|---|---|
| Growing the FAT file with more clusters, without writing zeros through them | all | done; tested on raspi3b and on the Mac | `extend` in `src/fs/fat.rs` |
| Growing BrambleFS: new size, regions and bitmaps, superblock last | all | done; tested on raspi3b and on the Mac with power cuts at every write | `grow` in `src/fs/bfs.rs` |
| When to grow, and the mount line | Pi | done; tested on raspi3b | `src/vfs/grow.rs` |

## When it grows

At every read-write mount of an existing store, the size the first start would choose now is worked out from the store file's size plus the card's free space: take 48 MiB off, halve it, cap it at 4092 MiB and round it down to a MiB. If that is at least 64 MiB and at least 25% more than the store's BrambleFS size, the store grows to it and the log shows one line:

```
mount: mmc0: bramble/system.bfs grew from 105.9 MB to 2.1 GB
```

A read-only card never grows, and a card without enough spare room is left as it is. `df`, `statfs`, Settings → Storage, System Information → Storage, Disk Utility and the space a Files window shows as available all ask the store for its size when they draw, so they show the new size at once.

## How it grows

1. **The FAT file.** `system.bfs` takes more clusters in steps of 64 MiB, each step a normal FAT extension: the new clusters are chained and ended first, then linked to the old last cluster, then the directory entry's size is written. Nothing is written into the new clusters. A step that runs out of room stops the extension at what it has.
2. **BrambleFS.** The store is mounted again through the longer file, and `Bfs::grow` raises the size to the new FAT size, never past it. If the number of 128 MiB bitmap regions stays the same, the bitmaps stay where they were and the superblock keeps version 1. Otherwise both bitmap copies for every region move to the first blocks of the new space, and the superblock becomes version 2, which records where the bitmaps are and where data begins. The old bitmaps of a version 1 store stay reserved below the first data block. Those of an earlier grow are freed. The change is one ordinary commit: every region's bitmap is written into the copy the next superblock names, the card is flushed, then the superblock is written and flushed. The commit after that writes every region of the other copy too.

## Why a power cut is safe

- Until the new superblock is on the card, the old superblock is the newest valid one. It names the old size and the old bitmaps, and nothing it uses has been written: the new bitmaps are in blocks past its end, and FAT only added clusters after the old ones.
- A torn superblock fails its checksum, so the store mounts at its old size. The superblock slot it overwrote held the commit before last.
- Once the new superblock is on the card, the store mounts at the new size. The next commit writes the other bitmap copy in full before its superblock, so a cut there falls back to the grown commit.
- Clusters past the BrambleFS size are harmless: the next start sees the store file already bigger, takes them into the store, and only asks FAT for the rest.
- A cut in the middle of a FAT step can leave one step's clusters chained but not yet linked to the file. The volume is marked not cleanly removed, so the background FAT check frees them during that start. Because steps are 64 MiB, the next start still has nearly all the room it had, and it grows.
- Kernels from before this change refuse a version 2 superblock. Until the grown store's next commit they fall back to the superblock from before the grow and mount the store as it was, which the next start of a newer kernel grows again; after that commit they leave the store alone and say it could not be opened.

## Tests

`make test-storegrow BOARD=pi3` runs `fs-host storegrow` on the Mac first:

- A store grown inside one bitmap region keeps the version 1 layout, a grow to the same or a smaller size changes nothing, and a read-only store refuses.
- Stores grown from 6000 to 40000 to 75000 blocks (one, two and three regions, so the second grow moves version 2 bitmaps again) and from 33000 to 70000, with a cut at every write of the grow, each torn after 0, 4 and 8 sectors, and at every write of the commit after it. Each cut mounts at the old or new size, checks clean, matches the model, grows on the next try and takes new files.
- A 400 MiB FAT32 image with a 40 MiB store and a neighbouring file, grown as the kernel does it in 16 MiB steps, cut at 54 of its 61 writes. Each cut mounts with every file, the next start grows it, the FAT check finishes, and `fsck_msdos` is clean.

Then it starts the Pi 3B test kernel in QEMU:

1. A 256 MB card made the way `scripts/sim.py` makes cards gets a 105.9 MB store. Files of 3 MiB and 2 MiB, a note, a symbolic link, modes 750, 711, 600, 640 and 604, and a second user's folder and files are written.
2. A second start on the same card leaves the store as it was.
3. `grow()` from `scripts/sim.py` copies the card onto a 4 GB one. The next start prints the grow line, `df` shows the bigger store, every file's SHA-512 and every mode, owner and size is unchanged, a 300 MiB file is written and read back with the same checksum, the Mac's store check is clean, and so is `fsck_msdos`.
4. From a copy of the card before the grow, the test kernel cuts the power at chosen writes of the grow (`storegrow.cut=N` on the command line, test kernel only): the first two, a third and two thirds of the way through, the 17th and 8th from the end, the last but one and the last. The cut writes half of that write's sectors and stops QEMU. Each cut store passes the Mac's check with every file at the old size. The next start grows it and keeps every file; when the cut left the card not safely removed, the test waits for the background FAT check to finish (the test kernel logs `vfs: background checks finished`). Then `fsck_msdos` is clean.

## Testing on hardware

Not done yet. On a Pi 3B, Pi 4 or Pi 5:

1. Start Bramble on a small card (1 or 2 GB) until it has made its store: the log shows `mount: mmc0: making bramble/system.bfs (...)`. Put some files in your home folder.
2. Shut down, copy every file on the card's boot partition to a bigger FAT32 card on a Mac or PC, and start from the bigger card.
3. The log should show `mount: mmc0: bramble/system.bfs grew from ... to ...`, then `keeps every folder on the card: store ...` with the new size. `df -h` and Settings → Storage show it. Your files are all there.
4. Start again: no grow line.
5. Optional: pull the power in the first second of step 2's start, then start again. The store should mount with your files, and grow.

## Not tested

- Any of it on a real Pi or a real card.
- A write-protected card in QEMU: its SD card model refuses read-only drives. The Mac test covers a read-only store refusing to grow, and the kernel only grows stores it mounts read-write.
- exFAT boot partitions: Bramble cannot make a store on them, so there is nothing to grow.
- Stores bigger than 4092 MiB: the FAT file limit keeps the store below 4 GiB.
