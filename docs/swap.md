# Swap

When free memory runs low, Bramble first drops clean pages of mapped files, which it can read again from their file, then writes anonymous pages that programs have not touched lately to a swap area, and reads them back on the next touch. Shared file mappings are written back to their own file instead. Only when memory and swap are both full is a process killed, by a fixed rule.

| Part | Boards | State | Code |
|---|---|---|---|
| Page-out and page-in of private anonymous pages (heap, anonymous `mmap`, thread and main stacks), copy-on-write shared ones included | all | done; tested on QEMU virt and raspi3b, not on hardware | `src/task/pageout.rs`, `src/task.rs` |
| Main stacks paged on demand instead of one block per process | all | done; tested on QEMU virt and raspi3b | `Task::load` and `initial_stack` in `src/task.rs` |
| Clean pages of mapped files (package files on the card included) dropped before anonymous pages are swapped | all | done; tested on raspi3b | `reclaim_for` in `src/task/pageout.rs` |
| Heavy paging held back while the desktop is in use, so the desktop keeps answering | all | done; tested on raspi3b | `gate` in `src/swap/mod.rs`, `io_wait` in `src/task.rs`, `Park::Page` in `src/shell/group.rs` |
| Programs, python3, `fork`, JIT code and node bigger than free memory, with the desktop up | Pi 3B (QEMU) | done; `make test-swap-pressure` | `user/linux/swappress`, `scripts/swap-pressure-test.py` |
| Page-out of shared anonymous memory (`MAP_SHARED` anonymous, shm, memfd) | all | done; tested on QEMU virt | `src/task/pageout.rs` |
| Dirty shared file pages written back to their file under pressure | all | done; covered by the existing file I/O tests, not by a pressure test | `src/task/pageout.rs` |
| Swap partitions (MBR type 0x82 or any partition, with a swap signature) | all | done; tested on a USB stick on QEMU virt | `src/swap/` |
| Swap files on FAT, exFAT and ext4 volumes | all | done; tested on USB sticks on QEMU virt and on the Mac with fragmented files | `src/swap/`, `extents` in `src/fs/` |
| Swap files on the card's BrambleFS store | Pi | done; tested on raspi3b and on the Mac | `src/fs/bfs.rs` |
| The card's own swap file, made at first start | Pi 3B, Pi 4, Pi 5 | done; tested on raspi3b with the setting turned on; never on hardware | `src/swap/mod.rs`, `system_swap` in `src/vfs.rs` |
| `mkswap`, `swapon`, `swapoff`, `swapctl`, the swapon and swapoff system calls | all | done; tested on QEMU virt | `src/shell/swapcmd.rs` |
| SwapTotal, SwapFree and SwapCached in `/proc/meminfo`; `/proc/swaps`; `free`, `top`, `sysinfo` and About This Bramble | all | done | `src/shell/procfs.rs`, `src/winserver/sysinfo.rs` |
| Out-of-memory killer | all | done; tested on QEMU virt | `oom` in `src/swap/mod.rs` |

## How it works

Free memory is the kernel heap's free space. Three marks come from the heap size: min is 1/128 of it, kept between 2 and 16 MiB; low is twice min; high is four times min.

- Below low, a background reclaimer started from the main loop's poll frees 32 pages at a time until free memory is above high, so a shell or desktop that is waiting for input stays responsive.
- When a program needs a page and free memory is below min, it reclaims up to 16 batches itself first, waiting for the swap writes. A pass that only clears access flags counts as progress. If a pass neither frees nor ages anything, further passes are skipped for 50 ms so a full system does not spin.
- Below half of min, user pages are refused and the out-of-memory rule runs.

Swap reads and writes run on core 0 and wait for the card, and core 0 also takes every system call and page fault, so while one program pages hard everything else queues behind its I/O. While the keyboard or mouse has been used at the desktop in the last 10 s, that time is paid back. After a swap read or write that took T, a process that has spent more than 20 ms on swap I/O lately waits up to T before its next fault that needs the card: a page that is in swap and not in the swap cache, or any page while free memory is below min. Background reclaim pauses for the same time. Each process's account drains at a quarter of real time, so a program that pages now and then is never held. Programs under `/System/`, such as the window server, are never held, even when they page. A waiting process is parked like a sleeping one; a signal still wakes it. So a program paging 1 GiB gets about half of core 0 while someone is using the desktop, and all of it otherwise. On the QEMU Pi 3B, a line typed into the Terminal took 45 to 50 s to show while `swappress` paged without this, and about 4 s with it, the same as with no pressure.

Each batch takes, in this order, until it has enough:

0. files in the file cache that no program maps any more (see "File cache" in [performance.md](performance.md)), oldest first, a whole file at a time. A program that needs a page below min drops these first even while further reclaim passes are being skipped.
1. clean pages of mapped files, such as shared libraries and data files mapped from the package files on the card. They are read again from the file when touched. If a pass finds none, file pages are not scanned again for 200 ms, so a system without mapped files does not pay for the scan.
2. anonymous pages: private pages of processes and pages of shared anonymous objects, alternating which comes first. A page that is all zeros is dropped without a write; a later touch gets a new zero page.
3. dirty pages of shared file mappings, written back to their file.

Reclaim is a clock (second-chance) scan. A page whose access flag is set has the flag cleared and is kept. A page whose flag is still clear on the next pass is taken. The access flag is managed in software: a cleared entry faults on the next touch, and the fault sets it again. Private pages are scanned with one hand that goes round the processes, resuming where the last scan stopped. The process asking for memory is scanned after all the others, so a program that runs short does not give up the pages it is about to read while an idle process holds pages it has not touched for longer. Another process is only taken from once its last full scan ended at least 2 s ago, so a page goes only after it has stayed untouched for that long; a small process that is scanned often, such as the shell, keeps the pages it uses while a big program pages. Programs under `/System/`, such as the window server, the desktop and the Terminal app, only have their flags cleared as the hand passes; their pages are taken only when two turns over every other process found nothing. Shared objects are scanned with their own hand. Each reclaim alternates which of the two it tries first, so cold shared memory is not kept at the expense of private memory.

Taken private pages are written to swap in batches of consecutive slots, and the page table entry becomes a swap entry. On a fault, the page is read back together with up to 15 neighbouring pages of the same mapping that sit in the neighbouring slots and belong to this process alone, in one read, while free memory is above min. Neighbours after the page are taken first, then those before it, so a program reading its memory backwards gets the same help as one reading forwards. One command per run rather than per page matters most on SD cards. While less than half of swap is in use, a page read back for a read keeps its slot in the swap cache, mapped read-only, so if it is taken again unchanged it is dropped without a write; the first write gives the slot up. When swap fills, the swap cache gives up its slots before any page is refused. After `fork`, the parent and child share pages read-only, counted in a reference table, so writes copy them. The counts are kept per run of 512 frames: a run that holds a shared page has a table of 512 counts, so counting a page is an index into it, not an insert into a tree of every shared page (that insert was 90% of a fork's time). The fork walks each 2 MiB leaf table of the parent once and counts that table's pages under one lock before it marks them copy-on-write and copies the entries into a new leaf table. If a new table or a run cannot be had, the fork fails with `ENOMEM` before that leaf table is changed, and the pages counted so far are given back when the half-built copy is dropped. `vfork` (`CLONE_VM | CLONE_VFORK`, which `posix_spawn` in glibc and musl uses) copies nothing: the child runs in the parent's address space, as on Linux, while the calling thread waits until the child calls exec or exits. A shared page goes to one slot. Every process that maps it gets that slot, and the swap cache keeps the frame and slot paired while more than one process holds the page, so they all see one copy after page-in.

Pages of shared anonymous objects are swapped as object pages. Pages of shared file mappings are never swapped. Once every mapping of a dirty page is removed, the page is written to its file through the VFS, then dropped.

These are never swapped:

- kernel memory, which includes GPU and DMA buffers and the page cache's own structures; reclaim only looks at user page tables and user-visible objects
- device objects, such as display buffers and GPU memory; they are never put on the reclaim lists, and the private scan skips every mapping that has an object behind it
- window surfaces, the window server's present surfaces and its bell page: they are pinned, because the window server and the display read them without a fault
- the program image (code and data loaded from the app file), which is still one block per process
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

Each process also has a memory limit, set when it starts. With swap on, it is the size of the kernel heap plus the free swap, so a program can grow past free memory and only the rule above stops it once memory and swap are both full. Without swap, it is half the free memory at start. It is never more than 4 GiB.

A shared anonymous page is found by futexes through its object and offset, not its frame, so a futex on a page that went to swap and came back at another address still wakes its waiters.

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

`make test-swap-pressure BOARD=pi3` (raspi3b, 960 MiB of RAM, 4 GB card with the preinstalled packages, 1280x720 desktop) runs one start with the normal QEMU kernel, so the desktop is up while it runs:

1. `swapctl default 384M` and `swapon -a` make the card's swap file. Root logs in at the desktop and the Terminal opens.
2. `swappress touch N`, a musl C program, fills N MiB (RAM plus a sixth of swap, about 1 GiB) across its `brk` heap, an anonymous `mmap` and 6 MiB of its main stack, then reads every page back, newest first, checking every word. It must report swap in use, and swap must be empty again after it exits.
3. `python3` does the same with a `bytearray` of N MiB: it writes a page number into every page backwards, then checks every page forwards, and reports the swap in use from `/proc/meminfo`.
4. Both at once, half the size each, piped together so they run side by side.
5. `swappress fork`: a parent fills 60% of free memory and forks; the child checks every page, rewrites half, checks again; the parent rewrites every third page meanwhile, then checks every page after the child exits. Copy-on-write pages come back from swap with the right owner's data.
6. `swappress jit`: 4 MiB of code pages written through a memfd mapped read-write and executed through a second read-execute mapping, and 4 MiB of anonymous code flipped with `mprotect`, run three rounds with RAM's worth of pressure between writing and running. Every function must return its own value after page-in. The app is packed with the `jit` permission.
7. node runs JIT-compiled functions while `swappress` presses memory, and they must return the same results every time.
8. `swappress hog` touches more than RAM and swap together. It must be killed with an out-of-memory message only after at least three quarters of swap is in use. Then swap is empty again, a small `swappress touch` works, and the desktop answers.

Before step 2 and after step 8, and every minute or so during steps 2 and 3, the test checks the desktop, taking turns between two checks. It types `echo alive$((1000+N))` into the Terminal and waits for the Terminal to print the sum, or it clicks Launchpad in the Dock and waits for the Launchpad to open, then closes it with Esc. Each time, a QEMU screen dump must show that the screen changed. The test fails if the desktop takes more than 20 s to answer.

The programs read their memory back newest first on purpose. A clock scan, like any least-recently-used rule, takes the pages a program touched longest ago, so a program that sweeps its whole memory in the same order again faults on every page of every sweep. That is how Linux and macOS behave too; on QEMU's slow SD card it would make each sweep take minutes.

`make test-fs SUITE=swap` checks swap files of 3 MiB in many pieces on FAT32, exFAT, ext4 and BrambleFS images on the Mac. It writes pages straight to the mapped blocks, then reads the file back through the file system. It also checks that a holed ext4 file is refused, and runs fsck.

## Testing on hardware

Not done yet. Steps for a Pi 3B, Pi 4 or Pi 5:

1. Make a card with `make sdcard` and start the Pi. The serial or Console log shows `swap: making bramble/swapfile (1.1 GB)` on the first start (536.9 MB on a 4 GB board, 268.4 MB on an 8 GB one), then `swap: mmc0:bramble/swapfile on, 1.1 GB`. The next start shows only the second line.
2. Run `swapon -s`, `cat /proc/swaps` and `free -m`. The Swap row shows the file's size.
3. Copy `build/swap-apps/swaptest.app` from `make test-swap` into `/Applications` on the card. Then run `swaptest touch 150`, `swaptest fork`, `swaptest shared`, `swaptest oom` and `swaptest self`. Each should end with `all ok`. Keep the desktop open meanwhile; it should keep drawing, and nothing under `/System/` should be killed.
4. With a USB stick, try `mkswap -s 256M /Volumes/STICK/swapfile`, `swapon /Volumes/STICK/swapfile` and `swapoff /Volumes/STICK/swapfile`. Also try a swap partition: `mkswap /dev/usb0-1p2` and `swapon /dev/usb0-1p2`, with the name from `lsblk`.
5. Time `swaptest touch 150` and watch the SD card light: page-out should come in bursts, and the desktop should keep up.
6. Copy `build/swap-apps/swappress.app` from `make test-swap-pressure` into `/Applications`. On a 1 GiB board, run `free -m`, then `swappress touch 1100`, `python3 -c 'b = bytearray(900 << 20); b[::4096] = bytes([1]) * len(range(0, len(b), 4096)); print(sum(b[::4096]))'`, `swappress fork 500` and `swappress jit 4 1000`. Each should finish (`all ok`, or the sum 230400 for python3), and `free -m` in a second Terminal tab should show Swap used rising meanwhile; About This Bramble shows the same under Memory. Note the times: they are bound by the card's write speed.
7. Run `swappress hog 3000`. It should be killed with `out of memory` only after the swap file is nearly full, and the desktop and the shell should keep working.

## Not tested

- Any of it on a real Pi, and SD card wear from swapping.
- `test-swap` runs on virt and raspi3b only, so the default swap file is tested on the Pi 3B kernel alone; QEMU has no Pi 5.
- Shared file mappings under memory pressure: the write-back path runs in the file I/O tests, but not with reclaim choosing the pages.
- The OOM killer choosing a desktop app: it uses the same signal path as `kill` from the Console, which the GUI tests cover. `test-swap-pressure` runs out of memory with the desktop up, but the program it kills is a shell command.
- Swap speed on a real card. QEMU's SD card moves about 5 MB/s, so `test-swap-pressure` takes long. Real cards differ a lot in how fast they write runs of 128 KiB.
- More than 8 areas at once: refused.

## Sources

Only public documents were used. No Linux, util-linux or other GPL source was read or downloaded.

- The `swapon(2)`, `mkswap(8)` and `proc(5)` manual pages, and public descriptions of the version 1 swap header: the `SWAPSPACE2` magic at the end of the first page, then version, last page, bad-page count, UUID and label at byte 1024. They also gave the `SWAP_FLAG_PREFER` and priority bits, and the `/proc/swaps` and `/proc/meminfo` formats.
- The musl C library headers (MIT) for the aarch64 `swapon` and `swapoff` system call numbers 224 and 225 and the `sysinfo` layout.
- Arm, *Arm Architecture Reference Manual for A-profile*: the access flag, access flag faults and translation table entry formats.
