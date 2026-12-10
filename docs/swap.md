# Swap

When free memory runs low, Bramble writes anonymous pages that programs have not touched lately to a swap area, and reads them back on the next touch. Shared file mappings are written back to their own file instead. When memory and swap are both full, a process is killed by a fixed rule.

| Part | Boards | State | Code |
|---|---|---|---|
| Page-out and page-in of private anonymous pages, copy-on-write shared ones included | all | done; tested on QEMU virt and raspi3b, not on hardware | `src/task/pageout.rs`, `src/task.rs` |
| Page-out of shared anonymous memory (`MAP_SHARED` anonymous, shm, memfd) | all | done; tested on QEMU virt | `src/task/pageout.rs` |
| Dirty shared file pages written back to their file under pressure | all | done; covered by the existing file I/O tests, not by a pressure test | `src/task/pageout.rs` |
| Swap partitions (MBR type 0x82 or any partition, with a swap signature) | all | done; tested on a USB stick on QEMU virt | `src/swap/` |
| Swap files on FAT, exFAT and ext4 volumes | all | done; tested on USB sticks on QEMU virt and on the Mac with fragmented files | `src/swap/`, `extents` in `src/fs/` |
| Swap files on the card's BrambleFS store | Pi | done; tested on raspi3b and on the Mac | `src/fs/bfs.rs` |
| The card's own swap file, made at first start | Pi 3B, Pi 4, Pi 5 | done; tested on raspi3b with the setting turned on; never on hardware | `src/swap/mod.rs`, `system_swap` in `src/vfs.rs` |
| `mkswap`, `swapon`, `swapoff`, `swapctl`, the swapon and swapoff system calls | all | done; tested on QEMU virt | `src/shell/swapcmd.rs` |
| SwapTotal, SwapFree and SwapCached in `/proc/meminfo`; `/proc/swaps`; `free`, `top` and `sysinfo` | all | done | `src/shell/procfs.rs` |
| Out-of-memory killer | all | done; tested on QEMU virt | `oom` in `src/swap/mod.rs` |

## How it works

Free memory is the kernel heap's free space. Three marks come from the heap size: min is 1/128 of it, kept between 2 and 16 MiB; low is twice min; high is four times min.

- Below low, a background reclaimer started from the main loop's poll frees 32 pages at a time until free memory is above high, so a shell or desktop that is waiting for input stays responsive.
- When a program needs a page and free memory is below min, it reclaims up to 16 batches itself first. A pass that only clears access flags counts as progress. If a pass neither frees nor ages anything, further passes are skipped for 50 ms so a full system does not spin.
- Below half of min, user pages are refused and the out-of-memory rule runs.

Reclaim is a clock (second-chance) scan. A page whose access flag is set has the flag cleared and is kept. A page whose flag is still clear on the next pass is taken. The access flag is managed in software: a cleared entry faults on the next touch, and the fault sets it again. Private pages are scanned per process, resuming where the last scan stopped. The process that is asking for memory, or that asked last, is scanned after all the others, so an idle process gives up its old pages before a busy one loses pages it is about to touch. Without this, a program reading through its memory while another sits idle kept evicting its own next pages. Shared objects are scanned with their own hand. Each reclaim alternates which of the two it tries first, so cold shared memory is not kept at the expense of private memory.

Taken private pages are written to swap in batches of consecutive slots, and the page table entry becomes a swap entry. On a fault, the page is read back together with up to 15 following pages of the same mapping that sit in the following slots and belong to this process alone, in one read, while free memory is above low. One command per run rather than per page matters most on SD cards. After `fork`, the parent and child share pages read-only, counted in a reference table, so writes copy them. A shared page goes to one slot. Every process that maps it gets that slot, and the swap cache keeps the frame and slot paired while more than one process holds the page, so they all see one copy after page-in.

Pages of shared anonymous objects are swapped as object pages. Pages of shared file mappings are never swapped. Once every mapping of a dirty page is removed, the page is written to its file through the VFS, then dropped.

These are never swapped:

- kernel memory, which includes GPU and DMA buffers and the page cache's own structures; reclaim only looks at user page tables and user-visible objects
- device objects, such as window surfaces mapped into an app without a copy; they are never put on the reclaim lists, and the private scan skips every mapping that has an object behind it
- memory locked with `mlock`, `mlockall` or `MCL_FUTURE`, and shm segments locked with `SHM_LOCK`
- pages of an object pinned with `Object::pin`
- pages the kernel is filling or copying for a fault, a `populate` or a copy-on-write copy at that moment. Block I/O into user memory is a copy made on core 0, so no user page is ever under device I/O.

A swap file's blocks are mapped once by `swapon`. A file with a hole, or with a first 4 KiB that is not in one piece, is refused. Pieces of the file that are smaller than a page are skipped. While the file is on, writing, truncating, removing or renaming it fails with `EBUSY`, and so does ejecting or unmounting its volume. BrambleFS keeps a checksum for every block, and swap writes go around the file system. So a BrambleFS swap file is marked, when it is mapped, to have no checksums. Without the mark it would read back as damaged after use.

Frames freed by reclaim, `munmap` and process exit go back to the kernel heap as one sorted batch, so the heap's free list is walked once per batch rather than once per page; after heavy swapping that list is long, and a big process's exit would otherwise hold up core 0.

If a swap write fails, that area is marked failed, the pages stay in memory, and later pages go to another area. If a swap read fails, the program gets a memory fault for that page. Core dumps read swapped-out pages from swap without bringing them back in.

`swapoff` first checks that the area's pages fit into free memory above the high mark plus the free space of the other areas. Then it stops new pages going there and reads every page back into the processes and objects that own it. The pages can be pushed on to the other areas while it does. If they do not fit, it refuses with `ENOMEM` and the area stays on.

## Out of memory

When a page cannot be found even after reclaim, the kernel picks the biggest process that is bigger than the one asking. It logs `swap: out of memory: killed PID (NAME), N MiB` and sends it SIGKILL. The asking process retries for up to 3 seconds while the victim exits. If no process is bigger, the asking process itself is killed and the same line is logged.

These processes are never chosen:

- the kernel and shell sessions, including those started by services such as sshd
- launchd, and root services started by it
- apps under `/System/`, such as the Finder, Settings, Console and Files
- zombies

So the desktop and the shell stay up.

The per-process memory limit is still checked first: half the free memory at start, plus the free swap.

## The card's swap file

On a Raspberry Pi, the boot volume gets `bramble/swapfile` at start-up if it is missing, and the file is turned on. Its size:

| Board memory | Swap file |
|---|---|
| up to 2 GiB (Pi 3B, 1 and 2 GiB Pi 4 and Pi 5) | 1 GiB |
| up to 4 GiB | 512 MiB |
| more | 256 MiB |

It is never more than a quarter of the volume's free space, and if that is under 64 MiB there is no swap file. `swapctl default auto|off|SIZE` saves the choice in `bramble/swap.conf`, and it takes effect at the next start or with `swapon -a`. QEMU and simulator builds default to `off`, so the cardless simulator has no swap unless swap is turned on by hand.

The file is made without writing zeros through it: the clusters are reserved and the signature is written, as for the BrambleFS store. If its size no longer matches a size setting, it is made again.

This happens after the volumes are mounted, well after the MMU is on. Nothing in the swap code runs earlier: its statics are constant, it makes no mailbox or MMIO calls of its own, and its only device I/O goes through the block layer once a swap area is on.

## Interface for file writeback

Another part of the system owns background writeback of dirty file pages. The two share these points:

- **The `DIRTY` bit on object page slots.** Background writeback (`task::flush_due`, called from `vfs::poll`) and `Object::writeback(from, to)` clear it only when no writable mapping exists. Reclaim first removes every mapping of a dirty page, then writes it with `Object::writeback` for that one page, so the per-page checksums and the dirty time stay right, and only then drops it.
- **`Object::pin(bool)`.** It keeps every page of an object resident; use it for buffers a device reads by address.
- **`crate::task::reclaim(pages)`.** It frees up to that many pages now. It returns how many it freed, and whether it cleared any access flags, so a caller can tell a pass that aged pages from one that found nothing. Writeback can call it, and so can anything else that needs memory.
- **`crate::swap::busy()`.** It is true while background reclaim has work. The main loop then wakes every millisecond.

Neither side holds a page across a `vfs::with` call, so their order does not matter.

## Tests

`make test-swap BOARD=virt` (QEMU virt, 512 MiB, 4 cores). The test kernel ends a session after 90 s, so the test runs as five short starts on the same disks:

1. `mkswap` of a 448 MiB partition and a 128 MiB FAT file, `swapon`, refusals (a mounted partition, a folder, the same area twice, `rm` and `umount` of a swap file), `/proc/swaps`, `/proc/meminfo`, `free`, `swapctl -l` and `-s`. A program touches 1.5 times RAM and checks every byte twice.
2. `fork` with copy-on-write under pressure: the parent and child each rewrite different pages, then check theirs. Two processes share an anonymous `MAP_SHARED` area under pressure, each writes half, and each checks both halves.
3. `swapoff` of the partition while a program holds 1.5 times RAM refuses with `ENOMEM`, because its pages fit neither in memory nor in the file, and leaves it on with every byte right. With 1.1 times RAM held, it moves the pages back in or to the file.
4. Out of memory: a smaller process outgrows the system and the bigger one is killed and logged. Then the biggest process outgrows it and is itself killed. The shell answers after both.
5. exFAT and ext4 swap files at higher priorities take pages first. A file with holes is refused. `swapoff -a` leaves SwapTotal at 0.

Afterwards the Mac checks the disks:

- whole test pages on the partition
- `fsck_msdos` and `e2fsck -fn` clean
- `debugfs` reads test pages inside the ext4 swap file through ext4 itself, so the mapped blocks are the file's blocks

`make test-swap BOARD=pi3` (raspi3b, 1 GiB, 2 GiB card) runs two starts:

1. `swapctl default auto` and `swapon -a` make and turn on `bramble/swapfile`.
2. The next start turns it on by itself without making it again. A 32 MiB BrambleFS swap file in `/root` takes pages first while two processes touch 1.0 times RAM between them; each stays under the per-process limit, which the small test card's swap file keeps low. After `swapoff`, the file reads back without checksum errors.

`make test-fs SUITE=swap` checks swap files of 3 MiB in many pieces on FAT32, exFAT, ext4 and BrambleFS images on the Mac. It writes pages straight to the mapped blocks, then reads the file back through the file system. It also checks that a holed ext4 file is refused, and runs fsck.

## Testing on hardware

Not done yet. Steps for a Pi 3B, Pi 4 or Pi 5:

1. Make a card with `make sdcard` and start the Pi. The serial or Console log shows `swap: making bramble/swapfile (1.1 GB)` on the first start (536.9 MB on a 4 GB board, 268.4 MB on an 8 GB one), then `swap: mmc0:bramble/swapfile on, 1.1 GB`. The next start shows only the second line.
2. Run `swapon -s`, `cat /proc/swaps` and `free -m`. The Swap row shows the file's size.
3. Copy `build/swap-apps/swaptest.app` from `make test-swap` into `/Applications` on the card. Then run `swaptest touch 150`, `swaptest fork`, `swaptest shared`, `swaptest oom` and `swaptest self`. Each should end with `all ok`. Keep the desktop open meanwhile; it should keep drawing, and nothing under `/System/` should be killed.
4. With a USB stick, try `mkswap -s 256M /Volumes/STICK/swapfile`, `swapon /Volumes/STICK/swapfile` and `swapoff /Volumes/STICK/swapfile`. Also try a swap partition: `mkswap /dev/usb0-1p2` and `swapon /dev/usb0-1p2`, with the name from `lsblk`.
5. Time `swaptest touch 150` and watch the SD card light: page-out should come in bursts, and the desktop should keep up.

## Not tested

- Any of it on a real Pi, and SD card wear from swapping.
- `test-swap` runs on virt and raspi3b only, so the default swap file is tested on the Pi 3B kernel alone; QEMU has no Pi 5.
- Shared file mappings under memory pressure: the write-back path runs in the file I/O tests, but not with reclaim choosing the pages.
- The OOM killer choosing a desktop app: it uses the same signal path as `kill` from the Console, which the GUI tests cover, but no test runs out of memory with the desktop up.
- More than 8 areas at once: refused.

## Sources

Only public documents were used. No Linux, util-linux or other GPL source was read or downloaded.

- The `swapon(2)`, `mkswap(8)` and `proc(5)` manual pages, and public descriptions of the version 1 swap header: the `SWAPSPACE2` magic at the end of the first page, then version, last page, bad-page count, UUID and label at byte 1024. They also gave the `SWAP_FLAG_PREFER` and priority bits, and the `/proc/swaps` and `/proc/meminfo` formats.
- The musl C library headers (MIT) for the aarch64 `swapon` and `swapoff` system call numbers 224 and 225 and the `sysinfo` layout.
- Arm, *Arm Architecture Reference Manual for A-profile*: the access flag, access flag faults and translation table entry formats.
