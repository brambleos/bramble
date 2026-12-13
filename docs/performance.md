# Performance audit and plan

Audit of 11 December 2026, Bramble 0.51.0, prompted by stalls on the Pi 5: every click on a window froze the desktop for seconds, animations dragged, and the first boot after writing a card was very slow for about five minutes. Four areas were audited: card I/O and memory, the kernel core, the window server, and the apps with their toolkit. Evidence is from QEMU (raspi3b) runs and two Pi 5 logs of 0.47.0 (a first boot and a later boot). See also [core0.md](core0.md), the earlier study of the Browser.

## What makes it feel slow

| What you feel | Main causes |
|---|---|
| Stalls of seconds after scrolling or clicking in a window | Apps take one input event, redraw the whole window and wait up to 100 ms for it to be shown, so fast scrolling queues seconds of redraws. A focus change redraws every window on screen. |
| Slow, jerky animations | Dock magnification, minimise, zoom, title-bar presses and Launchpad make a new display buffer every frame; each new page is a fault answered by core 0. Launchpad closing redraws the whole desktop every frame. Frames are paced from the end of the last one. |
| Very slow first boot | The card-package install copies 366 MB to /Packages and reads it back, then serves the packages from the card file anyway. Core 0 then stays busy for about 55 s more. Everything else waits for core 0 meanwhile. |
| Slow app launch | A file fault reads one 4 KB page from the card; nothing is kept after a program exits, so a second launch reads it all again. |
| Everything, a little | Log output goes to the serial port byte by byte on core 0 (87 µs a byte). A third of all system calls are clock reads. Every address-space switch and unmap flushes the whole TLB on every core, and every executable page wipes every core's instruction cache. |
| Everything, on the Pi 5 (fixed in 0.48.0) | The ARM clock was never raised from the firmware's default. |

Underneath most of these is one design choice: the kernel runs on core 0 only. Light use is fine (core 0 idle 18 of 19 s during a window drag under QEMU, 98% of waits under 100 µs), but anything that holds core 0 for long, above all the card driver polling its FIFO with no DMA or interrupts, stops every program at once.

## Measured on the card driver

The Pi 5 runs its card at 4-bit 50 MHz (High Speed, at most 25 MB/s), with no 1.8 V UHS modes. Data moves one 32-bit word at a time by polling on core 0. Under QEMU: 6.2–6.5 MB/s sequential on SDHCI, 3.3–3.6 MB/s on the Pi 3's sdhost, 124–312 µs per single block. After each write the driver also polls the card's status until programming ends.

## Phase 1: fixes in progress

Card I/O and memory:
1. Serve card packages in place without copying them to /Packages or reading them back.
2. Find and fix what keeps core 0 busy for 55 s after the first-boot install.
3. Read 64 KB around a file fault rather than 4 KB.
4. Drop the extra status poll after SDHCI writes.
5. If time allows: keep clean file pages after a program exits, within a memory budget.

Kernel core:
1. Serial log through a transmit ring drained when idle.
2. Add up queued scroll-wheel events, as mouse moves already are.
3. Instruction-cache invalidation by address; TLB flush by address for small ranges.
4. Answer clock reads on the calling core.
5. If time allows: a faster kernel memcpy/memset, or a free list of page frames.

Window server:
1. On a focus change redraw only the two windows involved; promote a window to a plane only once it moves; draw window borders over the border band only.
2. Reuse display-plane and scratch buffers; map new display buffers fully when they are made.
3. Launchpad closing blends against one snapshot.
4. Pace frames from each frame's start.
5. Ask for the status text less often; read the Wi-Fi signal at most every ~10 s; size the compose pool to the cores that run apps.

Apps and toolkit:
1. Every app handles all waiting events before it draws.
2. Settings redraws at most every 150 ms while busy.
3. Reuse the window buffer on resize.
4. Release builds with opt-level 3, LTO, one codegen unit and panic=abort (Files and Preview keep unwinding).
5. Remove idle polling: Files' 2 s re-list, Settings' 1 s preference read, Terminal's per-pass allocation.
6. If time allows: thumbnails from the JPEG's EXIF preview; Settings' wallpaper decoding off the interface thread.

## Phase 2: larger changes

In order of expected gain:
1. Card transfers by DMA with interrupt completion (ADMA2 on Pi 4/5, the BCM DMA engine for sdhost on Pi 3), and block requests that let core 0 answer other calls while the card works. Needs a fallback to polling if DMA fails, and testing on a Pi.
2. Keep file pages after exit, if phase 1 did not finish it.
3. A zero-copy base layer: a double-buffered display plane the window server draws into, so no full-screen copy on core 0.
4. Per-process translation tables with ASIDs, so a switch no longer empties the TLB (also most of the ~70 µs per user run).
5. A vDSO for the clock and fast paths for futex and non-blocking readiness, if the phase 1 clock change is not enough.
6. UHS SDR50/SDR104 on the Pi 5 (1.8 V switch, tuning); worth it only with DMA.
7. Thumbnail cache on disk; glyph cache that evicts gradually; text measuring without drawing.
8. Blocked calls retried every 10 ms should wait for a targeted wake-up.

Not performance, but found on the way: Firefox stalls on the Pi 3 (even in headless screenshot mode) while it works on `virt`.

## File cache

Files on the card (the store, card volumes and package layers) keep their pages after the last program using them exits. Without it, every launch read every page it touched from the card again, one fault at a time.

- What is kept: every file object made for a mapping of a file on a block volume, in `FILES.kept` (`src/task/pagecache.rs`), with a last-used counter. Files in the RAM disk are not kept (their data is already in memory), nor are files on network shares, which can change behind the kernel's back, nor files of a package layer that has been replaced.
- Reads: `read`, `pread`, `copy_file_range`, `splice`, program loading and every other `Vfs::read_at` of a regular file on a block volume are served from the same file object that mappings use (`read_through` in `src/task.rs`), so a file read once is not read from the card again, and a read sees a shared mapping's unwritten stores. Pages missing from a read are loaded with one card read per run of up to 64 pages. A file that has no object yet and is bigger than a quarter of free memory is read around the cache, as is anything when free memory is below the low mark or a page cannot be had; those reads still see a mapping's unwritten stores. Swap files are never cached. Faults load pages with `read_raw`, which never goes through the cache.
- Budget: files that no program maps may hold a quarter of free memory (counting what they hold as free), at least 16 MiB, and never so much that free memory falls below the high mark; at most 4096 files. `trim_files`, run from the VFS poll at most every 100 ms, drops the least recently used clean ones beyond that. Mapped files do not count: their pages are in use.
- Pressure: reclaim drops unmapped cached files first, oldest first, before any page of a running program (see [swap.md](swap.md)). If a kernel allocation fails, the heap frees every page of every unmapped clean cached file and tries once more, so cached pages scattered through the heap cannot stop a large allocation. Process memory limits, `/proc/meminfo` (`Cached`, `MemAvailable`) and `free` (buff/cache, available) count the cache as free.
- Writes: `write`, `pwrite`, `copy_file_range` and `splice` into a file on a block volume go into the file's cached pages and mark them dirty (`write_cached` in `src/vfs.rs`, `Object::buffer` in `src/task.rs`) instead of writing the card each time. A write past the end first sets the new size on the volume, which on the store only changes the inode, so `stat` and other programs see the size at once; on the first buffered write after a flush the modification time is set too. A partly written page that is not cached is read in first. Dirty pages go to the card in runs of up to 256 pages: from the VFS poll once a file has had dirty pages for 5 s (64 pages per pass), at once when a file has 1,024 pages written since its last flush, and on `fsync`, `fdatasync`, `sync`, eject and before a file with dirty pages is removed. The store then commits them within 2 s. `close` no longer commits volumes on the card (the store, packages, devtools); removable and network volumes still commit on every `close`. A write falls back to the old direct path when the volume has less than 64 MiB free (so a full volume still fails the write itself), when free memory is at or below the low mark, a page cannot be had, a page is in swap, or the file is a swap file, on a network share or on a retired layer. Write errors from the card (a full volume, a failing card) show at `fsync` (and at `close` on removable volumes), as on Linux, and the pages stay dirty. Files in the RAM disk are written in place, so `pwrite` and `ftruncate` there cost the size of the change instead of the size of the file.
- Queued card writes: on cards whose driver queues requests (Pi 4 and Pi 5; not Pi 3 or read-only cards), the store hands each run of file data blocks to the card queue (`Handle::write_async`) and goes on; the copy-on-write blocks, checksums and tree entries are set at once, so only the card wait leaves core 0. Writes go out in order, a later read of the same blocks waits for them, and a commit first flushes the queue, collects every result and writes the superblock only if all of them landed; a failed write fails the store, which `fsync` then reports. The periodic commit waits while writes are queued, up to four commit periods. `fsync` and `fdatasync` write the file's dirty pages, then park the caller until the store's queued writes have landed (woken when the card completes a request) and commit after the restart, instead of waiting on core 0. Gaps of up to 8 clean resident pages between dirty ones are written with them, so a run is one card command instead of several.
- Read misses: `read` and `pread` of a cached file on the store or a package image ask the card for missing pages in runs of up to 64 (`pagein::fetch_mapped`, with the block map from the volume) and park until they arrive, then restart; every missing run is queued before parking. Pages read this way, and pages faulted in, are checked against the store's block checksums as they are installed, so a block rewritten while the read was in flight is read again instead of cached stale.
- Raw writes: settings and boot files written straight to the system volume (`Vfs::save`, `boot_files`, used by updates) flush and drop the cached pages of that volume's folders afterwards, so no cached copy outlives a change made beside the cache.
- Staying right: `write`, `pwrite` and `truncate` change the cached pages in place, as they always did for mapped files. Removing a file (also when `rename` replaces it), retiring a package layer, unmounting or losing a volume, and a failed write drop the cached file. A file whose size no longer matches is not reused when it is mapped again. Dirty pages from shared mappings stay cached until written back, then can be dropped.
- Locking: `FILES` is one spin lock owning both the weak map of file objects and the strong cache; objects never point back at it, so there are no cycles. Whether a cached file is unused (`Rc::strong_count == 1`) is only decided under that lock, and objects are dropped after it is released. The allocator's relief path only uses `try_lock`, runs on core 0 only, allocates nothing, and frees only the pages of objects that are neither dirty nor in use; the emptied objects stay cached, with their VFS holds, until trimmed.
- Page state: a file object (`Object`, an `Rc` used on core 0 by mappings, shared memory and the window server) keeps its pages in an `Arc<Pages>` (`src/task/pages.rs`): the page slots, size, write-back sums, dirty time, counts and three flags (`retired`, `mirror`: the object holds exactly the file's bytes and size; `writeback`: buffered writes are allowed) under one spin lock. Core 0 takes it for short stretches and never while it waits for the card: it reads or writes into a buffer and locks only to install or copy pages. `Pages::quick_read(offset, len, copy)` and `Pages::quick_write(offset, data)` answer a read or write of at most 64 KiB without the VFS, the card or an allocation, using `try_lock`, and return `None` whenever core 0 must answer: a page that is missing or in swap, a retired object or one that is not a mirror, and for writes anything past the end, an object with no dirty pages yet (so core 0 sets the modification time and checks the volume's room first), or one with 1,024 pages waiting. Core 0 uses them first in `read_cached` and `write_cached`, which skips the per-call file lookup when every page is in memory; other cores reach them through a weak link from the open file. Frames are only freed under the lock or after the slot was cleared under it, so a copy never reads a freed page; write-back clears a dirty bit only if no write came after its copy (a change counter, then the page sum). `Pages` has no drop of its own: the `Object` empties and retires it on core 0 (writing back, freeing swap slots and frames, releasing the VFS hold), so the last `Arc` may go on any core. Removing a file, a volume or a cached object retires it.

Measured under QEMU (raspi3b, GPU=sim, `make test-browser-speed`): the second Browser launch read 0 file pages on faults to open its window instead of 1,011 (11.3 s of core 0), and opened it in 4.2 s instead of 15.7 s; over its whole run it read 9 pages instead of 1,216. Reading a 24 MiB file on the store with `read` in 64 KiB pieces (`make test-pcache`) took 5.0 s the first time and 75 ms the second, against 5.2 to 5.9 s every time before.

## Checking on the Pi 5

With the card in and the Pi on the network, compare with the 0.47.0 logs:
- `cpu: ARM clock … raised to …` near the top of the log, and the CPU loop timing (0.74 s before the clock fix, about 0.25 s expected).
- First boot: the time to `desktop:` and the wallpaper line (32.7 s and 21.3 s before), Bluetooth ready (43.2 s before).
- `desktop stats`: frame time and input delay; Launchpad and Dock frame-time lines.
- Fast scrolling in Files and Settings: the window should stop moving as soon as the wheel does.
