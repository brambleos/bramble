# Bramble

A Unix-compatible operating system for the Raspberry Pi. The kernel is written new in Rust; the userland is ports of proven tools, and the few parts that come from other projects are listed in THIRD-PARTY.md. Priorities, in order: reliability, then speed.

## Decisions

- **Language:** Rust `no_std` for the kernel, with assembly only for boot and exception entry.
- **Boards:** Pi 3B/3B+, Pi 4 and Pi 5 (plus CM4/CM5). One SD card boots all three; each board has its own kernel image.
- **Unix compatibility:** the kernel implements the Linux arm64 system call interface, so POSIX programs built against musl run unchanged: shells, coreutils, editors, OpenSSH. POSIX behaviour is checked with the Linux Test Project, the Open POSIX Test Suite and musl's libc-test.
- **Must have:** SSH, and a graphical desktop with our own desktop manager.
- **Deferred:** 3D GPU acceleration, Bluetooth, camera and audio.
- **Not written from scratch:** cryptography and the userland tools. The kernel is ours; POSIX compatibility is what lets proven tools run on it.

## Why Rust over C++

- **Runtime performance:** equal in practice. Both compile through LLVM to the same class of machine code.
- **Quicker to build:** memory and data-race bugs in a kernel cost days each on real hardware, and Rust removes most of them at compile time.
- **Reliability:** the same guarantees are what make a kernel that does not crash.

## Architecture

- **Kernel:** monolithic, in safe Rust where possible. Drivers live in the kernel, so the hot path has no message hops.
- **Processes:** run at EL0 in their own address spaces; the kernel lives in the high half (TTBR1). A crashing program cannot take the system down.
- **Linux ABI:** static musl binaries first (the smallest surface), dynamic linking later.
- **POSIX core:** fork with copy-on-write, `posix_spawn`/`vfork` fast path, signals, pipes, ttys and ptys with job control, threads (`clone`, futex), `mmap`, sockets, `poll`/`epoll`, `/proc`, `/dev`.
- **Fast I/O:** Linux's io_uring interface, so programs can batch I/O through shared rings with one mode switch per batch.
- **Shared-nothing per core:** each core has its own scheduler, allocator and run queues, with message passing between cores and no global locks on hot paths.
- **Zero-copy buffers:** network packets, page-cache pages and window surfaces are mapped, not copied.
- **Drivers:** poll-mode under load, interrupts when idle. Tickless timer.
- **Memory:** huge pages for the kernel and large buffers, no swap.

## Reliability

- **Filesystem:** ext4 with a journal and metadata checksums for the root and data partitions. It gives POSIX semantics (permissions, owners, hard links, symlinks, atomic rename), and Linux's own `e2fsck` is an independent checker after our power-cut tests. (littlefs, my first pick, lacks permissions, owners and links.)
- **Disk layout:** a FAT32 boot partition that we write at runtime only inside its `bramble` folder (settings and home folders, until the data partition exists); two read-only system slots (A/B) checked against a hash at boot; an ext4 data partition.
- **Updates:** written to the inactive slot. On the Pi 4 and 5, the firmware's own tryboot (`autoboot.txt`) boots the new slot once and falls back if it is not committed. The Pi 3 has no tryboot, so it uses our watchdog and a boot counter.
- **Watchdog:** the power-management watchdog reboots a hung system (15 s, all three boards). A kernel panic prints its message and reboots after 10 seconds.
- **Memory protection:** kernel code is read-only, data is never executable, the first 512 KiB (null pointers) and a 256 KiB stack guard below the 256 KiB boot stack are unmapped. A stack overflow is caught on a separate emergency stack and reported, not silently corrupting memory.
- **Power-cut testing:** thousands of simulated power cuts in QEMU against the filesystem and the update path.
- **No panics in normal operation:** errors are values; every hardware wait is bounded; every boot runs a self-test.
- **Lossless input:** drivers pause the hardware instead of dropping data when a buffer is full.
- **Recommended storage:** industrial pSLC SD cards, or NVMe on the Pi 5. Cheap SD cards can corrupt data that was already written when power is cut.

## SSH

- **Server:** Dropbear first (smaller POSIX surface), then OpenSSH, both built statically against musl and run unchanged.
- **Kernel work it needs:** TCP/IP and sockets, ptys, `fork`/`exec`, `poll`, users and permissions.
- **Algorithms:** Ed25519 keys, Curve25519 key exchange, ChaCha20-Poly1305 (the Pi 3 and 4 lack ARMv8 AES instructions). Key-only login.

## Desktop

- **Display:** the firmware framebuffer on all three boards (done as a text console), then the hardware video scaler (HVS): each window is its own plane, so the hardware blends windows with no CPU or GPU work.
- **Display server and desktop manager:** ours, running as normal processes. They speak a core subset of the Wayland protocol (shared-memory buffers), so existing toolkits can be ported later.
- **Rendering:** CPU drawing with NEON, damage tracking so only changed pixels are redrawn.
- **Input:** USB keyboard and mouse through a USB host driver on every board: DWC2 on the Pi 3, VL805 xHCI over PCIe on the Pi 4, and xHCI in the RP1 chip on the Pi 5.
- **Remote desktop:** the compositor can stream its output over SSH, so the desktop works headless.

## Board differences

- **Pi 3:** no GIC, so it has its own interrupt controller driver. Ethernet is on USB (LAN9514; LAN7515 on the 3B+), so networking needs the USB driver first. Wi-Fi is a CYW43438 on the Arasan SDHCI (GPIO 34–39).
- **Pi 4:** GIC-400; Ethernet is GENET on the SoC; USB is a VL805 chip behind PCIe.
- **Pi 5:** Cortex-A76; peripherals above 64 GiB; security firmware (TF-A) at EL3, so secondary cores start through PSCI calls, not spin tables. Ethernet, USB and the GPIO header sit behind the RP1 chip on PCIe. With `pciex4_reset=0` we can inherit the firmware's PCIe set-up and reach RP1 before writing our own PCIe driver. The two chip steppings (C1, D0) number the debug UART interrupt differently; the kernel reads the stepping register. Wi-Fi is a CYW43455 on the SoC's SDIO2 controller.

## Phases

Effort is an estimate for one experienced developer.

| # | Deliverable | Effort | State |
|---|---|---|---|
| 1 | Boot on Pi 3, 4 and 5: serial and HDMI console, exception vectors, MMU with read-only code and guard pages, timer, both interrupt controllers, panic reboot, watchdog, self-test | 4–6 weeks | done: Pi 3 and 4 in QEMU, Pi 5 on the real machine |
| 2 | Real hardware: Pi 3 and Pi 5 boot and pass the self-test; network or serial boot for fast iteration | 2–4 weeks | Pi 5 done: 0.175.0 starts from the SD card and serves SSH and web pages over the network (22 December 2026); network and serial boot not yet |
| 3 | High-half kernel, page allocator, all four cores (spin tables, PSCI), per-core scheduler, watchdog | 6–8 weeks | |
| 4 | EL0 processes, Linux system calls for static musl binaries, initramfs; BusyBox shell on the console | 8–10 weeks | stand-in until then: console login (SHA-512 crypt accounts built into the kernel) and a built-in shell with ~65 coreutils-style commands on an in-memory file system |
| 5 | VFS, fork with copy-on-write, signals, pipes, ttys and ptys, job control; Linux Test Project runs | 10–12 weeks | fork, exec, signals, pipes, threads, ptys with a line discipline, process groups and sessions done; Ctrl-Z job control and the Linux Test Project not yet |
| 6 | SD/eMMC drivers, ext4 with journal, power-cut tests checked by `e2fsck` | 10–12 weeks | mount layer, MBR/GPT, FAT12/16/32 and exFAT read-write for USB drives done, with power-cut tests checked by `fsck_msdos` and `fsck_exfat` and a background check for drives not ejected properly; SD card and ext4 next |
| 7 | Ethernet (GENET on Pi 4, RP1 on Pi 5), Wi-Fi (Pi 3B, Pi 5), TCP/IP, sockets, epoll, io_uring | 10–12 weeks | in-kernel IPv4, DHCP, DNS, TCP client, ping, wget and curl done in QEMU (virtio-net); Wi-Fi (SDIO, brcmfmac, WPA2 through the chip's own supplicant) for Pi 3B and Pi 5 written and wired to Settings, working on the real Pi 5, untested on the Pi 3B; RP1 Ethernet on Pi 5 written, untested on hardware, with routing that prefers Ethernet and falls back to Wi-Fi; GENET not yet |
| 8 | SSH: Dropbear, then OpenSSH | 3–4 weeks | Dropbear done in QEMU (virt): password and key login, pty sessions, commands with exit status, `sshd` as a launch daemon that can start at boot; in use on the Dell Wyse 5070 and answering on the Pi 5; the OpenSSH client tools are a package, its server not yet |
| 9 | USB host: DWC2 (Pi 3), xHCI (Pi 4 and 5), hubs, hot-plug, keyboard and mouse, mass storage, Pi 3 Ethernet | 12–16 weeks | keyboard, mouse, mass storage, hubs and hot-plug done in QEMU (DWC2, xHCI); split transactions, VL805 and RP1 untested on hardware; Pi 3B and 3B+ Ethernet (LAN9514, LAN7515) written, untested on hardware |
| 10 | HVS compositor, display server, toolkit, desktop manager | 16–20 weeks | stand-in until processes exist: an in-kernel desktop (CPU compositing with damage tracking, TrueType text, PNG/JPEG/BMP/GIF decoding, light and dark mode, login screen, menu bar, dock, windows, Files, Terminal, Calendar, System Settings, Monitor, System Information) done in QEMU; HVS planes for the pointer, dock, menu bar, menus and dragged windows on the Pi 3B and Pi 5, working on both boards and checked in QEMU against a software model of the HVS |
| 11 | A/B updates with rollback, benchmarks against Linux on the same boards, tuning | ongoing | |
| 12 | Native toolchain: GCC and binutils on Bramble, C and C++ | 3–4 weeks | GCC 16.2, binutils 2.47 and musl 1.2.6 build static-PIE C and C++20 programs on Bramble in QEMU (virt), from a read-only archive on the boot partition mounted at `/usr`; not yet tried on hardware |
| 13 | Archive and compression tools from upstream, installable with `pkg` | 1–2 weeks | Info-ZIP zip 3.0 and unzip 6.0, GNU tar 1.35, GNU gzip 1.15 and libarchive 3.8.11 (bsdtar, bsdcpio, bsdunzip) built static by `make archivers` and round-tripped through `pkg install` in QEMU (virt): zip↔unzip, zip→bsdtar and zip→bsdunzip, tar and bsdtar plain archives, bsdtar writing and reading .tar.gz, gzip compress/test/decompress. `utimensat`, `statfs`, `fstatfs` and `utime` had to be added and the extended-attribute calls made to answer `EOPNOTSUPP`. Not working: `tar -z` (GNU tar forks /bin/sh, the shell starts inside the app and the compressor never runs, so tar dies on a broken pipe) and `tar tf` on a file under /tmp written by another program. Not tried on hardware. The seven packages are published to the repository host and `make test-repo` installs them from there; on top of them the Archive Utility app (sdk/apps/archive) puts a window on them, which needed `clone` as fork, `execve`, `wait4` and `pipe2` in the windowed app's own syscall path — now in, driven by `make test-archive-gui` on BOARD=pi3. |

Total: roughly three to four years for one developer.

## Targets

- **Boot:** kernel entry to login prompt in under 1 s. The firmware stage before it is outside our control.
- **POSIX:** pass rate on the Linux Test Project and Open POSIX Test Suite, tracked per release.
- **Network on Pi 4/5:** line-rate gigabit on one core, lower tail latency than Linux on the same test.
- **Desktop:** 60 frames a second at 1080p on the Pi 4 and 5, input-to-screen latency under one frame.
- **Interrupt latency:** worst case under 10 µs.

## Main risks

- **POSIX surface:** it is enormous, and compatibility is measured, not assumed. Static musl first keeps the first target small.
- **Pi 5 I/O:** almost everything is behind RP1 on PCIe, with thin documentation. Circle and the Linux drivers are the references.
- **USB:** three different host controllers, and DWC2 is awkward. Phase 9 is the likeliest to overrun.
- **HVS:** documented mainly through the Linux vc4 driver. The fallback is CPU compositing with NEON.
- **Beating Linux:** the gain comes only from specialisation, so benchmarks start as soon as networking works.
