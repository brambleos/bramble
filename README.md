# Bramble

A Unix-compatible operating system for Raspberry Pi 3, 4 and 5, written from scratch in Rust. See [PLAN.md](PLAN.md).

## Build and run

Needs rustup (stable, installed by `rust-toolchain.toml`) and QEMU.

```sh
make                  # build/pi3/kernel8.img (BOARD=pi4 or BOARD=pi5 for the others)
make run              # boot the Pi 3 build in QEMU with a USB keyboard and mouse; Ctrl-C to quit
make run BOARD=virt   # the same on QEMU's virt machine, which has an xHCI USB controller and a network card
make test-all         # self-tests, keyboard, mouse, hot-plug, USB storage, desktop, Wi-Fi pane, network and app tests in QEMU, and a Pi 5 build
make test-image       # picture decoders on the host: PNG, JPEG, BMP and GIF against reference decoders, plus fuzzing
make test-fs          # FAT and exFAT drivers on the host against macOS-made images, fsck_msdos and fsck_exfat, power cuts, background checks and fuzzing (macOS only)
make clippy           # lint every board
make adduser NAME=me  # add or change an account (asks for the password)
make sdcard           # build/sdcard: one SD card that boots Pi 3, 4 and 5
```

The default login is `root` with password `root`, from `scripts/default-accounts`. `make adduser` writes your own accounts to `accounts` (not committed, `/etc/passwd` layout with SHA-512 crypt hashes), which replaces the default in SD card builds; QEMU builds always use the default.

QEMU has no Pi 5 model and its Pi 4 model has no PCIe, so USB on those boards is only tested on hardware. `BOARD=virt` is a test board that exercises the same xHCI driver the Pi 4 and 5 use. `make test-input` types keys, moves the mouse, and unplugs and re-plugs the keyboard through the QEMU monitor.

## Real hardware

1. Format an SD card as FAT32 with an MBR partition table (Raspberry Pi Imager's "Erase" option does this).
2. Run `make sdcard` and copy everything in `build/sdcard` to the card.
3. Connect a monitor, a USB keyboard and a mouse, and power on. The boot log and self-test appear on screen; "ready" means it passed. Each USB device is listed as it is found (for example `usb0-1.2: 046d:c31c keyboard, low speed`).
4. Log in as `root` / `root` (the password shows as `*`), then type `help` for the commands. The built-in shell has the everyday GNU coreutils and friends: `ls cat cp mv rm ln readlink mkdir rmdir touch chmod stat du df find grep sort uniq head tail wc cut tr tee seq printf echo date sleep env sha512sum base64 ps top htop uptime free` and more, with pipes, `>`, `>>`, `<`, `;`, `&&`, `||`, `$VAR`, quotes, `*` `?` `[]` and `~`. Ctrl-C stops a command, and `cat > file` takes typed text until Ctrl-D. Every folder except `/tmp`, `/dev` and the system folders (`/System`, `/Applications`, `/bin`, `/etc`, `/Volumes`, `/Packages`) is kept on the SD card. That covers home folders, `/root` and anything made at the top level, such as `/projects`. It all lives in BrambleFS, a copy-on-write file system with checksums, inside one preallocated file, `bramble/system.bfs`, on the boot partition. Symbolic links (`ln -s`) work there and in the in-memory folders; hard links (`ln`) only in BrambleFS. The file takes half the free space, at most 4 GB. The card is never repartitioned. Changes reach the card within 2 seconds and at every `sync`, shutdown and restart, and a power cut always leaves the last commit intact. At the first start, the old `bramble/home` folders are copied in and the originals are left as they were. Without an SD card (QEMU virt, or QEMU with no `-drive if=sd`) folders live in memory. Bramble only ever writes inside the `bramble` folder of the boot partition. When it is online it sets the clock from pool.ntp.org and checks again every 6 hours; until then it starts from the last time it saw, or the build time. Set the clock by hand with `date -s "2026-12-07 10:00"` or from a server with `timesync [SERVER[:PORT]]`. Tab completes commands and file names and the up arrow recalls earlier ones. Moving the mouse shows a pointer, which turns amber while a button is held. Keyboards and mice can be plugged in and out at any time.

Where the output appears:

- **Screen:** HDMI on the Pi 3; the HDMI port next to the power socket (HDMI0) on the Pi 4 and 5.
- **Serial, Pi 3 and 4:** GPIO 14 (TX) and 15 (RX), 115200 baud, 3.3 V. Typed characters echo back.
- **Serial, Pi 5:** the 3-pin debug connector between the HDMI ports, 115200 baud (for example with the Raspberry Pi Debug Probe).

## Desktop

With a screen attached, Bramble starts a graphical desktop: a login screen, a menu bar with the berry menu (About, System Settings, Monitor, Restart, Shut Down, Log Out) and, on the right, the keyboard layout (US or GB), a Wi-Fi menu, Spotlight (also Cmd+Space: finds apps, settings panes and files in your home folder), Control Centre (Wi-Fi, keyboard layout, Dark Mode, display, and on the Pi 5 the CPU temperature and fan) and the clock, a dock, and windows you can move, resize, zoom, minimise and close. The first login opens a Terminal window; each Terminal window runs its own shell with colour, 2,000 lines of scrollback, mouse selection, copy and paste. Files and Terminal windows take tabs (Cmd+T, Ctrl+Tab, Window → Merge All Windows or Move Tab to New Window).

The dock holds five apps:

- **Files:** browse folders as icons or a list (sortable by name, date, size or kind), with Back, Forward and a sidebar of favourites, the Bin and drives. Pictures show as thumbnails, made in the background for the icons on screen and kept for the last 192. Double-click opens folders, text files and pictures; Space previews the selected file and closes the preview again. Get Info (Cmd+I) shows kind, size (folders are counted in the background), location, modified date, picture dimensions, drive capacity and format, and owner, group and everyone permissions, which the owner can change by clicking them on disks that keep permissions. Drag items to move them, or to copy them when the target is another drive; rubber-band selection, rename, new folder, copy and paste, and type-to-select all work. Plugged-in drives appear in the sidebar and on the desktop, with an eject button.
- **Bin:** at the end of the dock, full or empty. Cmd+Backspace moves items to `~/.Bin`, which remembers where each came from; in the Bin the same keys put them back. Option+Cmd+Backspace deletes at once and Shift+Cmd+Backspace empties the Bin, both after asking. Items on a drive are deleted (after asking) rather than moved.
- **Terminal:** System Settings → Terminal (or Cmd+, in Terminal) picks one of eight colour schemes, the font (DejaVu Sans Mono, JetBrains Mono, Fira Mono or Courier Prime), the size (9 to 24 pt) and the window opacity (30 to 100 %), with a preview. Changes apply to open windows at once.
- **Calendar:** a month view starting on Monday, with today marked and the ISO week shown; it also opens when you click the clock in the menu bar.
- **Monitor:** CPU load and memory over the last minute.
- **System Settings:** Wi-Fi, Network, About, Storage (with Eject), Date & Time (24-hour clock, date in the menu bar, time zone, and setting the clock), Appearance (Light, Dark or Auto, which is dark from 7 pm to 7 am, and the accent colour), Desktop & Dock (size, magnification, open-app dots, drives on the desktop), Displays, Wallpaper (six Bramble wallpapers, plain colours, or any PNG, JPEG, BMP or GIF in Pictures, Desktop, Downloads or on a drive), Keyboard (repeat speed and delay, U.S. or British Mac layout), Mouse (tracking speed, natural scrolling, double-click speed), Users & Groups (administrators add and remove accounts and reset passwords; everyone can change their own) and Terminal.

Right-click (or Ctrl+click) the desktop for New Files Window, New Terminal Window, Change Wallpaper… and System Settings…; right-click in Files for item, folder and drive menus. Settings are saved to `bramble/settings.txt` on the SD card a moment after each change and at Restart or Shut Down. It is plain text that you can edit on another computer; a damaged or half-written file is ignored in favour of the previous copy.

| Keys | Action |
|---|---|
| Cmd+N / Cmd+W | new / close window |
| Cmd+1 / Cmd+2 | Files as icons / as a list |
| Cmd+[ / Cmd+] / Cmd+Up | back / forward / enclosing folder in Files |
| Cmd+O, Return, Cmd+E, Cmd+I, Space | open, rename, eject, Get Info, preview in Files |
| Cmd+Backspace / Option+Cmd+Backspace / Shift+Cmd+Backspace | move to the Bin (put back in the Bin) / delete now / empty the Bin |
| Cmd+T, Ctrl+Tab, Ctrl+Shift+Tab | new tab, next tab, previous tab |
| Shift+Cmd+N, Shift+Cmd+H | new folder, home folder in Files |
| Cmd+C / Cmd+V / Cmd+A | copy / paste / select all (Terminal and Files) |
| Cmd+K | clear the scrollback |
| Cmd+plus / Cmd+minus / Cmd+0 | bigger / smaller / normal text |
| Cmd+M, Cmd+Tab, Cmd+Q | minimise, next window, quit the app |
| Cmd+, | System Settings (the Terminal pane from Terminal) |
| Shift+Cmd+Q | log out |

On a PC keyboard the Windows key is Cmd, and Ctrl+Shift+letter works too. The serial console keeps its own login alongside the desktop. Everything is drawn by the CPU into memory and only the changed parts reach the screen. The look follows macOS, but the artwork is our own and the fonts are Inter, DejaVu Sans Mono and subsets of JetBrains Mono, Fira Mono and Courier Prime (licences in `assets/fonts`). `dmesg` shows the boot log.

## Network

`ip addr`, `ip route`, `ifconfig`, `ping`, `host`, `wget` and `curl` (plain HTTP; HTTPS is not supported yet). Addresses come from DHCP. In QEMU the virt board has a virtio network card (`make test-net`). Ethernet on the Pis is not written yet.

On the Pi 5, Bramble runs the Active Cooler or case fan from the CPU temperature with the same steps as Raspberry Pi OS: off below 50 °C, then four speeds at 50, 60, 67.5 and 75 °C, each dropping back 5 °C lower. The boot log shows the temperature and fan speed. Without this the fan runs at full speed.

## Packages

`pkg` installs signed apps from a repository over HTTP into `/Packages`, which is kept on the SD card (`bramble/packages`) and searched before `/Applications`. The built-in repository is `http://62.31.7.76:8471/` (midi-serv).

```sh
pkg repo URL [KEY]   # set the repository (and its Ed25519 public key; the built-in key otherwise)
pkg update           # fetch and check the package list
pkg list | search WORD | info NAME | installed
pkg install NAME…    # also reinstalls a damaged package
pkg upgrade | remove NAME… | verify
```

Changing anything needs root. The list (`index`) is signed with Ed25519 and carries a serial number that may never go down, so a changed, re-signed or older list is refused; each app's size and SHA-512 are in the signed list and checked before it is written. Files are written next to the old one and swapped in, so a power cut leaves the old or the new version. An app in `/Packages` only runs if `pkg` installed it and its SHA-512 still matches, so a copied or changed file is refused. HTTPS is not supported yet; the signature is what makes plain HTTP safe.

`scripts/pkgrepo.py` builds a repository: `keygen KEYFILE`, then `build RECIPES REPO KEYFILE`, where each recipe line is `NAME VERSION FILE SUMMARY`. `scripts/build-repo.sh` builds the apps in `sdk/packages.txt` with the SDK and publishes them; the repository on midi-serv is built with it in `/media/drive3/bramble` and served by nginx on port 8471 (`nginx/bramble-repo.conf` there), only the `index`, `index.sig` and `pool/` files. `make test-pkg` (BOARD=virt) runs installs, upgrades and every refusal against a throwaway repository.

## Wi-Fi (Pi 3B and Pi 5)

The built-in Wi-Fi chip (CYW43438 on the Pi 3B, CYW43455 on the Pi 5) appears as `wlan0`. Join a network in Settings → Wi-Fi (click a network, type the password, Join), use the Wi-Fi menu in the menu bar, or use the shell:

```sh
wifi scan
wifi connect "My network" mypassword
wifi status
wifi disconnect
```

Open and WPA2 networks work (WPA2/WPA3 mixed networks join as WPA2); WEP, WPA3-only and enterprise networks are refused. A dropped connection is retried by itself. To join at start-up, create `wifi.conf` in this folder before `make sdcard`:

```
ssid=My network
psk=mypassword
```

It is git-ignored and goes into `bramble-firmware.cpio` on the card, so the password sits unencrypted on the SD card; it is not visible to users of the running system. The chip's firmware (Cypress licence, `boot/firmware/LICENCE.cypress`) is loaded by the Pi's boot firmware from the same file (`initramfs` in `config.txt`) and shows up read-only in `/lib/firmware`. Bramble lets the chip do the WPA2 handshake itself, which needs firmware built with the in-chip supplicant (`idsup` in the version string): for the CYW43455 that is Raspberry Pi's "minimal" build (7.45.241, `cyfmac43455-sdio-minimal.bin` in RPi-Distro/firmware-nonfree); their "standard" build leaves it out and refuses with "not supported by this Wi-Fi firmware". QEMU has no Wi-Fi chip; `make test-gui` uses a simulated one to test the Settings pane.

## USB

| Board | Controller | Notes |
|---|---|---|
| Pi 3 | DWC2 | Keyboards and mice sit behind the board's own high-speed hub, so they use split transactions. |
| Pi 4 | VIA VL805 xHCI over PCIe | The kernel starts PCIe itself and asks the firmware to load the VL805 firmware. |
| Pi 5 | Two xHCI controllers in RP1 | Needs `pciex4_reset=0` in `config.txt` (the SD card build sets it) so the firmware's PCIe set-up survives. |

Supported: USB sticks, disks and card readers (bulk-only mass storage; `lsblk` lists them), boot-protocol keyboards and mice (U.S. or British Mac layout; Option types the layout's characters, such as # on Option-3 in British, and never sends Esc; Shift, Ctrl, Caps Lock and Num Lock with LEDs, arrows and function keys as ANSI sequences, key repeat), USB 2.0 hubs up to five deep, and hot-plug. SuperSpeed hubs are left alone; their USB 2.0 half carries the keyboard and mouse.

Drives mount by themselves at `/Volumes/NAME` and appear on the desktop and in Files: FAT12, FAT16, FAT32 and exFAT read and write, with MBR or GPT partition tables (NTFS and Linux file systems are named and skipped). Eject a drive before unplugging it (the eject button in the Files sidebar, right-click → Eject, Cmd+E, or Settings → Storage); one pulled out while mounted is reported, and what was already written stays intact. A drive that was not ejected properly can still be used while it is checked in the background; space lost to the interruption comes back when the check finds nothing wrong, and a drive with real damage stays usable without freeing anything until Windows or macOS has repaired it.

If something fails, the reason is printed on screen and the rest of the system keeps running. After a kernel panic the message stays on screen for 10 seconds, then the board reboots.

## Apps

Programs run at EL0 from Bramble's own `.app` files. Type a path (`/Applications/hello.app`, `./hello.app`) or the name of an app in `/Applications` (`hello.app`). Its output goes to the shell, so pipes and `>` work, and Ctrl-C stops it (`$?` is 130). An app that faults is killed with one line, for example `null.app crashed: data abort reading 0x0 at pc 0x40000112e0`, and `$?` is 128 plus the signal number (139 for a bad access, 132 for an undefined instruction). A damaged file is refused with the reason, for example `hello.app: damaged (hash does not match)`, and `$?` is 126. Apps in the initrd's `apps/` folder appear read-only in `/Applications`.

```sh
make apps        # build user/ and tools/pack, then pack every test app into build/apps
make test-apps   # BOARD=virt or BOARD=pi3: run them all in QEMU, plus damaged files, Ctrl-C and 200 runs
```

**Format (version 1, little-endian).** A 96-byte header: magic `BRAMBLE\0`, version u16 = 1, flags u16 = 0, header size u32 = 96, file size u64, entry u64 (an offset into the image), image size u64 (a page multiple up to 64 MiB), stack size u32 (a page multiple from 16 KiB to 8 MiB), then u32 offset and length/count pairs for the manifest (at most 4 KiB), the segment table (at most 16 rows) and the relocation table (at most 1,000,000 entries), then u32 program-header count (1 to 64) and u64 program-header offset (an offset into the image), then zeros. Without the `home` permission an app cannot read or write the user's folder, without `drives` it cannot reach /Volumes, and anywhere else it may only read, and only under /Applications and /etc; every app may read and write /dev/null. The manifest is UTF-8 `key = value` lines: `name` and `version` are required and `permissions` is an optional comma list of `home, drives, network, window`. Each 32-byte segment row holds file offset u64, file size u32, flags u32 (1 read, 2 write, 4 execute), image offset u64 (page-aligned) and memory size u64; the rest of the memory size is zero-filled, segments may not overlap or share a page, and write with execute is refused. Each relocation is a u64 image offset, 8-aligned and outside execute segments, where the loader adds the load address to the u64 stored there. The last 64 bytes are the SHA-512 of everything before them. Every offset and count is checked before anything is allocated.

**SDK.** `sdk/` has a Rust and a C template plus `sdk/README.md`; `bramble-app new rust|c NAME` copies a template and `bramble-app build [--release]` builds it and packs `NAME.app` (see sdk/README.md for the flags it uses).

**pack.** `pack INPUT.elf OUTPUT.app --name NAME --version V [--permissions a,b] [--stack SIZE]` turns a static PIE (ET_DYN) aarch64 ELF into an `.app`: its PT_LOAD segments become segments, its lowest address becomes image offset 0, and its R_AARCH64_RELATIVE relocations become the relocation table. A thread-local block (PT_TLS) is allowed: as on Linux, the program sets up its own thread pointer from the program headers, which musl does. Anything else (an interpreter, shared libraries, other relocation types, a writable and executable segment) is refused with the reason.

**Building an app.** Add a crate under `user/apps/` that depends on `user/rt` and add its name to `APPS` in the Makefile:

```rust
#![no_std]
#![no_main]

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    rt::println!("Hello from a Bramble app");
    0
}
```

`user/.cargo/config.toml` builds for aarch64-unknown-none with `-C relocation-model=pie` and links a static PIE with rust-lld (`-pie --no-dynamic-linker -z max-page-size=4096`). `rt` gives `_start`, `print!`, `println!`, `eprintln!`, a panic handler that prints the message and exits with 101, and the system calls under their Linux names.

**System calls** follow the Linux arm64 convention: `svc #0` with the number in x8, arguments in x0–x5 and the result in x0; every other register is kept, and errors come back as negative errno values. The table is in `src/syscall.rs`.

Linux arm64 programs built against musl (C with `zig cc -target aarch64-linux-musl`, Rust with `aarch64-unknown-linux-musl`) run unchanged once packed. Supported, by group:

- **Processes:** `clone` as fork and vfork (each child gets a copy of the memory), `execve` (the new program keeps at most the permissions of the old one, and windowed apps are refused), `wait4` with `WNOHANG`, `exit`, `exit_group`, `getpid`, `getppid`, `gettid`, `setpgid`, `getpgid`, `setsid`, `getsid`, `set_tid_address`. Children show in `ps`, `top` and `htop` and end with the program the shell started.
- **Threads:** `clone` with `CLONE_THREAD` (shared memory, files and signal handlers, `CLONE_SETTLS`, `CLONE_PARENT_SETTID`, `CLONE_CHILD_SETTID`, `CLONE_CHILD_CLEARTID`), so pthreads and Rust's `std::thread` work. `futex` WAIT, WAIT_BITSET (with timeouts on either clock), WAKE, WAKE_BITSET, REQUEUE and CMP_REQUEUE. Threads run on every core; a signal sent to the process goes to a thread that does not block it.
- **Signals:** `rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`, `kill`, `tkill`, `tgkill`. Handlers get a Linux signal frame (registers, FP/SIMD state and the old mask) and `SA_RESTART`, `SA_NODEFER`, `SA_RESETHAND` and `SA_RESTORER` work. Ctrl-C sends SIGINT to the foreground process group; a write to a pipe nobody reads raises SIGPIPE; a dead child raises SIGCHLD; a fault raises SIGSEGV, SIGBUS or SIGILL, which a handler may catch.
- **Files and pipes:** `openat` (with `O_NOFOLLOW`, `O_CLOEXEC`, `O_NONBLOCK`), `read`, `write`, `readv`, `writev`, `pread64`, `pwrite64`, `lseek`, `close`, `dup`, `dup3`, `fcntl`, `pipe2` (64 KiB, writes up to 4 KiB are atomic), `ppoll` on terminals, pipes and sockets, `newfstatat`, `fstat`, `statx`, `getdents64`, `mkdirat`, `unlinkat`, `renameat`, `renameat2`, `symlinkat`, `linkat`, `readlinkat`, `faccessat`, `fchmod`, `fchmodat`, `fchown`, `fchownat`, `ftruncate`, `fsync`, `getcwd`, `chdir`, `fchdir`, `umask`. Paths are checked against the app's permissions after every symbolic link is followed, so a link cannot reach outside them.
- **Sockets** (apps with the `network` permission): IPv4 TCP and UDP through `socket`, `bind`, `listen`, `accept`, `accept4`, `connect` (blocking or non-blocking), `getsockname`, `getpeername`, `sendto`, `recvfrom`, `sendmsg`, `recvmsg`, `setsockopt`, `getsockopt` (`SO_ERROR`, `SO_RCVTIMEO`, `TCP_NODELAY`), `shutdown`, and `read`/`write` on them. `socketpair` (AF_UNIX) works without the permission. `/etc/hosts` and `/etc/resolv.conf` (kept in step with DHCP) let musl's `getaddrinfo` resolve names.
- **Terminal and descriptors:** `ioctl` TCGETS/TCSETS (raw and cooked modes), TIOCGWINSZ, TIOCGPGRP, TIOCSPGRP, TIOCGSID, FIONBIO, FIONREAD, FIOCLEX and FIONCLEX.
- **Memory and time:** `brk`, `mmap` (anonymous), `munmap`, `mremap`, `mprotect`, `madvise`, `nanosleep`, `clock_nanosleep`, `clock_gettime`, `getrandom`, `prlimit64`, `sysinfo`, `uname`, `sched_yield`, `sched_getaffinity`, `futex`, `prctl`.

A pointer the app may not read or write gives -EFAULT (-14). Any other number gives -ENOSYS (-38), and the shell prints `NAME.app: unknown system call N` the first time each number is used in a run. A blocked call (an empty pipe or socket, `wait4` on a running child, a futex, `ppoll`) parks only that thread; the others keep running, and long-running ones move to the other cores.

**Memory.** An app gets a 1 GiB window at 0x40_0000_0000 with its own level-2 table and level-3 pages from the kernel heap, zeroed before they are mapped and freed when it ends. The image starts at 0x40_0001_0000, so the first 64 KiB are unmapped and null pointers fault, and the stack ends at the top of the window with unmapped space below it. Code pages are read-only, data pages never executable, and kernel mappings are neither readable nor executable from EL0. Every pointer an app passes is checked against its own page tables.

**Not yet.** IPv6, AF_UNIX sockets with paths, shared memory, job control (stopping and resuming with Ctrl-Z) and dynamic linking.
