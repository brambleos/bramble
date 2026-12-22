# Linux glibc programs

Bramble runs unmodified arm64 Linux programs built against glibc, taken from Debian 13 (trixie) .deb files, beside
its own musl programs, much as FreeBSD's Linux layer or WSL 1 do. The Debian files live in a compat tree,
`/usr/compat/debian`, which the `debian-base` and `debian-gtk` packages install. Nothing from Debian is linked into
the kernel: glibc (LGPL) and the GPL programs are ordinary user programs loaded from files.

| What | State |
|---|---|
| Debian `ls`, `bash`, `dash`, `python3` 3.13, `perl` 5.40, `git` 2.47, `curl` 8.14, coreutils, `dpkg-query` | run from zsh and the built-in shell, on virt and pi3 (`make test-glibc`) |
| TLS (static, dynamic, `dlopen`ed), threads, cancellation, signals, C++ exceptions across libraries, locales, iconv, NSS files, `/proc/self` | checked by a test program built with Debian's gcc (`user/linux/glibctest`) |
| glibc and musl programs starting each other | checked both ways (`mrelay`) |
| GTK 3 (`gtk3-demo`) through the Wayland bridge | runs on pi3 GPU=sim (`make test-glibc-gui`) |
| Installing from packages (`pkg install debian-base`) | runs on pi3 with a card (`make test-glibc-pkg`) |
| `dpkg-query -W`, `dpkg -S` | work against the database the tree carries |
| `dpkg -i`, `apt` | not tried, see below |
| Firefox ESR 153 | headless: loads a page over HTTP, runs its script and saves a screenshot, on virt (`make test-glibc-firefox`); on the Pi 3 desktop it installs from the card and starts from the Launchpad but shows no window, see [Firefox](#firefox) |
| Thunderbird ESR 140 | on the emulated Dell's desktop: opens from the Launchpad, sets up an account, reads, writes and sends mail over TLS (`make test-wyse-thunderbird`), see [Thunderbird](#thunderbird) |

## Using it

```
sudo pkg install debian-base        # 4 parts of 60 MiB and a meta package, 216 MiB
sudo pkg install debian-gtk         # GTK 3, icons and fonts, 88 MiB more
/usr/compat/debian/usr/bin/bash
/usr/compat/debian/usr/bin/python3 -c 'print("hello")'
GDK_BACKEND=wayland NO_AT_BRIDGE=1 GSETTINGS_BACKEND=memory /usr/compat/debian/usr/bin/gtk3-demo
```

The programs are not on `PATH`; give their full path, or add `/usr/compat/debian/usr/bin` to it. Inside a
Debian program, `/usr/bin/bash` means Debian's bash (see [Paths](#paths)), so scripts with `#!/bin/bash` or
`#!/usr/bin/env python3` work when started by a Debian program. GTK needs `NO_AT_BRIDGE=1` (there is no
accessibility bus) and `GSETTINGS_BACKEND=memory` (dconf is left out, since it needs D-Bus).

## Layout

The tree is a Debian root (merged /usr, as trixie has it) under `/usr/compat/debian`:

```
/usr/compat/debian/bin -> usr/bin
/usr/compat/debian/lib -> usr/lib
/usr/compat/debian/lib/ld-linux-aarch64.so.1 -> aarch64-linux-gnu/ld-linux-aarch64.so.1
/usr/compat/debian/usr/lib/aarch64-linux-gnu/      glibc, libstdc++, GTK and the rest
/usr/compat/debian/usr/lib/locale/C.utf8 ...       compiled locales (C, en_US, en_GB, pl_PL UTF-8)
/usr/compat/debian/etc/ld.so.cache                 made by Debian's ldconfig at build time
/usr/compat/debian/var/lib/dpkg/                   status and file lists for dpkg-query
/usr/compat/debian/usr/share/doc/bramble-compat/   packages.txt, sources.txt, one .sources per package part
```

Why this shape:

- It is a whole root, not libraries mixed into `/usr/lib`. glibc and musl both want `/lib/ld-*.so.1`,
  `libc.so.6` and `/usr/lib` to themselves; keeping Debian under one prefix means neither can load the other's
  libraries, and the musl system stays exactly as it was.
- It sits under `/usr` because files packages may only hold `usr/` paths, so it can be installed and removed
  by `pkg` like any other package, and it is kept on the card.
- It keeps Debian's own paths inside, so `ld.so.cache`, `dpkg` lists, gconv modules, locale archives,
  `/usr/lib/python3.13`, Perl's `@INC`, GTK modules and every hard-coded path in Debian's binaries are right
  without patching anything. Absolute symlinks in the .debs are made relative at build time so they stay inside
  the tree.
- Bramble's own `/etc/passwd`, `/etc/group`, `/etc/hosts`, `/etc/resolv.conf`, `/home`, `/tmp`, `/proc` and `/dev`
  show through, because the tree has none of its own (see below).

## Paths

A process is a glibc process when its ELF names a loader under the compat root in PT_INTERP, carries a GNU
ABI-tag note, or is Debian's `ld-linux-aarch64.so.1` started directly. For such a process, and every process it
`exec`s that is also glibc, an absolute path is looked up as FreeBSD's Linux layer does: the path under
`/usr/compat/debian` if it exists, else the native path, else the compat path when its parent folder exists
there (so new files land in the tree's own folders). `/proc` and `/dev` always pass through. The loader
named in PT_INTERP is taken from the tree, and its library folders (`/usr/compat/debian/lib`, `.../usr/lib`)
are allowed for executable mappings beside Bramble's own.

## Kernel changes

New code is in `src/compat.rs` (recognising glibc programs, the path rule, links) and `src/shell/compat.rs`
(the added system calls), with small hooks elsewhere:

| Change | Where |
|---|---|
| Glibc processes: path lookup through the compat root (open, stat, exec, and every call that takes a path) | `shell/compat.rs::path_of`, used by `shell/app.rs` and `shell/group.rs` |
| A per-process "[sigpage]" with `mov x8, #139; svc #0`, used as the return address of signal handlers when no SA_RESTORER is given (glibc never gives one on arm64) | `task.rs`, `shell/group.rs` |
| AT_HWCAP and AT_HWCAP2 in Linux's bit layout, and AT_PLATFORM "aarch64", for glibc processes (glibc chooses its string routines from them) | `compat.rs::hwcap`, `task.rs` |
| `/proc/self/cmdline` holds every argument (it held only the name) | `task.rs`, `shell/ownproc.rs` |
| `getdents64` fills `d_off`, so `telldir` and `seekdir` work | `shell/files.rs` |
| Programs under the compat root get the `network` and `jit` permissions, as on Linux (curl needs sockets, Firefox maps memory read, write and execute) | `compat.rs::permissions`, `app.rs` |
| `memfd_create` reads its flags as 32 bits, as Linux does (Firefox passes junk in the upper half) | `shell/app.rs` |
| Links from packages: after every `pkg` command and at boot, links listed in `usr/compat/debian/usr/share/bramble-compat/*.links` are made, and ones no longer listed are taken away | `compat.rs::settle`, `shell/pkgetc.rs` |

System calls added (appended to the table; none renumbered):

| Number | Call | How |
|---|---|---|
| 169 | `gettimeofday` | from CLOCK_REALTIME; the time zone is zeroed |
| 138 | `rt_sigqueueinfo` | delivers `si_value` with SI_QUEUE, as `sigqueue` needs |
| 452 | `fchmodat2` | `fchmodat` with AT_SYMLINK_NOFOLLOW; EOPNOTSUPP on a link, as Linux |
| 269 | `sendmmsg` | one `sendmsg` per entry, `msg_len` filled in |
| 213 | `readahead` | accepted, does nothing |
| 30, 31 | `ioprio_set`, `ioprio_get` | accepted; get reports best-effort level 4 |

Already there and now checked against glibc: `clone3` answers ENOSYS (glibc falls back to `clone`), `rseq`
answers ENOSYS (glibc runs without it), `statx`, `faccessat2`, `prlimit64`, `getcpu`,
`/proc/self/maps`, `/proc/self/exe`, `/proc/self/status`, `/proc/self/fd`, AT_RANDOM, AT_SECURE, AT_EXECFN,
AT_PHDR, AT_BASE, and the TLS layout (TPIDR_EL0 just past glibc's thread descriptor, static TLS in the program
and its libraries, dynamic TLS in `dlopen`ed ones).

## Building the tree

`scripts/debroot.py` fetches and unpacks Debian on the Mac; it needs only Python, plus Docker for the second
stage.

- `debroot.py build LIST...` reads Debian's signed-release chain (`InRelease`, then `Packages.xz`, then each
  .deb, each checked against the SHA-256 the level above gives), resolves dependencies (Pre-Depends, Depends,
  alternatives, virtual packages; a `!name` line leaves a package out), unpacks the .debs in pure Python,
  makes absolute links relative, sets up `update-alternatives` links from the maintainer scripts, writes
  `var/lib/dpkg/status` and the file lists, and writes the manifests. Downloads are cached in
  `build/debian/cache`. `--keyring FILE` also checks the `InRelease` signature with `gpgv`; without it the
  `InRelease` SHA-256 is recorded in `packages.txt`.
- `debroot.py configure TREE LOCALES` runs the steps maintainer scripts would, with Debian's own tools inside an
  Alpine container (arm64, so no emulation): `iconvconfig`, `localedef`, `glib-compile-schemas`, the pixbuf
  loaders, the MIME, icon and font caches, and `ldconfig`.
- `debroot.py run TREE DIR CMD` runs a command in the tree; it builds the tests with Debian's gcc and the
  `python3` launcher.
- `debroot.py pack` makes the files packages; `debroot.py sources` fetches the source packages.

Debian's `/usr/bin/python3.13` is a fixed-address (ET_EXEC) program, which cannot load in Bramble's user
address range. It is replaced by a six-line PIE launcher (`sdk/debian/python3-launcher.c`) built with Debian's gcc
against Debian's `libpython3.13.so`, which is the same interpreter. Every other program in the lists is PIE.

| Make target | What |
|---|---|
| `make debian-base` | `build/debian/base` from `sdk/debian/base.list` (226 MiB) |
| `make debian-gtk` | `build/debian/gtk`: base plus `sdk/debian/gtk.list` (323 MiB) |
| `make debian-gui` | `build/debian/gui`: the GTK list alone, for the GUI test (150 MiB) |
| `make debian-firefox` | `build/debian/firefox`: GTK plus `firefox-esr` (605 MiB) |
| `make DEBIAN_ARCH=amd64 debian-thunderbird` | `build/debian-amd64/thunderbird`: GTK plus `sdk/debian/thunderbird.list` (283 MiB of its own) |
| `make debian-sdk` | `build/debian/sdk`: gcc, g++, make and libc6-dev, for building tests (346 MiB, not shipped) |
| `make debian-pkgs` | the packages, in `build/debian/pkg` |
| `make debian-sources` | the Debian source packages of everything shipped, in `build/debian/sources` |

## Packages

Files packages hold regular files only, so each meta package carries
`usr/compat/debian/usr/share/bramble-compat/NAME.links` (path and target per line), and the kernel makes the
links after `pkg install` (and at boot, and again after `pkg remove`, when it removes them; it records what it made in
`usr/compat/debian/var/lib/bramble-compat/links`). Files are packed first-fit into parts of at most 60 MiB, each
under the 64 MiB index limit; a single file larger than that (Firefox's `libxul.so`) gets a part of its own, which
`pkgrepo.py build` lists in `pool/index-large`, the index for packages from 64 to 256 MiB.

| Package | Parts | Files | Links |
|---|---|---|---|
| `debian-base` 13.8 | 60.0 + 60.1 + 60.1 + 35.9 MiB, and an 18 KiB meta package that depends on them | 5,649 | 304 |
| `debian-gtk` 13.8 (depends on `debian-base`) | 60.3 + 27.7 MiB, and a 13 KiB meta package | 3,809 | 130 |
| `debian-firefox` 153.5.1 (depends on `debian-gtk`) | 60.0 + 163.7 (`libxul.so`, in `pool/index-large`) + 57.7 MiB, and a 3 KiB meta package | 215 | 21 |
| `firefox` 153.5.1 (an app; needs `debian-firefox`) | 66 KiB: the Launchpad's Firefox, `sdk/debian/firefox-launcher.c` | | |
| `debian-thunderbird` 140.12.0, amd64 (depends on `debian-gtk`) | 34.7 + 165.6 (`libxul.so`) + 83.4 MiB (`omni.ja`; both in `pool/index-large`), and a 3 KiB meta package | 155 | 20 |
| `thunderbird` 140.12.0 (an app; needs `debian-thunderbird`) | 53 KiB: the Launchpad's Thunderbird, `sdk/debian/thunderbird-launcher.c` | | |

`debian-gtk` holds only files that `debian-base` lacks, GTK's own caches (schemas, pixbuf loaders, icons, MIME,
fonts) included. Four files exist in both trees and stay as `debian-base` has them: `etc/ld.so.cache` (glibc
then finds GTK's libraries by searching `/usr/lib/aarch64-linux-gnu`, where they all are), `var/lib/dpkg/status`
(so `dpkg-query` does not list GTK's packages), and the two tree-wide manifests (each package carries its own,
below). `debroot.py pack` reads every package back and compares it with the tree before it finishes.

Licences and sources: every Debian binary and source package, with versions, is in
`/usr/compat/debian/usr/share/doc/bramble-compat/packages.txt` and `sources.txt` (66 source packages in
`debian-base`, 118 with `debian-gtk`); each package also carries
`usr/share/doc/bramble-compat/NAME.sources` (the meta package: every binary and source package with files in
that package, with versions and the `InRelease` SHA-256), and each part a `.sources` file for its own files.
Every Debian package's `copyright` file is kept in `usr/share/doc`. `make debian-sources` downloads the
exact `.dsc`, `.orig.tar.*` and `.debian.tar.*` of each into `build/debian/sources/NAME_VERSION/` (118 source
packages, 571 MiB), checked against Debian's `Sources.xz`, for the repository to offer under `pool/src`.

dpkg: `dpkg-query -W` and `dpkg -S` read the status file the build writes, and work. `dpkg -i` and
`apt` were not tried: maintainer scripts call `ldconfig`, `update-alternatives` and friends, which would run,
but `pkg` owns the tree's files and `pkg verify` would report anything dpkg changed, so the two would need a rule
about who owns what first.

## Firefox

Firefox ESR 153.5.1 (`make debian-firefox`, a 605 MiB tree with a 171 MiB `libxul.so`) is the stretch goal.
`make test-glibc-firefox BOARD=virt` boots virt with 3 GiB and the tree in the initramfs, prints
`firefox-esr --version`, then runs `firefox-esr --headless --screenshot` on a page served by the host, with a
script that changes the heading, and checks the PNG it writes: most of it the page's teal, with the white heading
text. It passes: the PNG is 1366 by 768, 97% teal, with "Firefox on Bramble 42" in white, so
the page loaded, its script ran and the page was drawn.

The blockers met on the way, in order:

1. Unknown system calls: `readahead` (213), `ioprio_get` (31) and `sendmmsg` (269), all added; `cp -r` of a
   profile needed `fchmodat2` (452), added.
2. Every child process crashed writing to address 0 (`MOZ_CRASH`) right after start, and the parent started new
   ones in a loop: the child's `mmap` of read, write and execute memory was refused with EACCES, since raw ELF
   programs had no `jit` permission. Programs under the compat root now get `jit`, as every Linux program has.
   The fork server also failed then ("SubprocessExecInfo receive error"); it is off in the test's profile and was
   not tried again after the fix.
3. `memfd_create` failed with EINVAL: Firefox passes the 32-bit flags with junk in the upper half of the register.
   The kernel now reads them as 32 bits, as Linux does.
4. With the default profile the parent process stayed busy for over ten minutes under QEMU (Remote Settings,
   region lookup, Safe Browsing, telemetry, several content processes) and never took the screenshot. The test's
   `user.js` turns those off and asks for one content process and no fork server; then the screenshot takes
   about a minute.
5. Firefox's sandbox needed seccomp-bpf, which Bramble lacked, so `make test-glibc-firefox` sets
   `MOZ_DISABLE_CONTENT_SANDBOX=1`. Bramble now has seccomp ([seccomp](seccomp.md)), and
   `make test-seccomp-firefox BOARD=virt` takes the same screenshot with the sandbox on: Web Content, Socket, RDD
   and WebExtensions processes show `Seccomp: 2` in `/proc/PID/status`. There are no user namespaces, so Firefox
   skips its empty-root and network isolation and keeps to seccomp and its file broker.
6. Not blocking, seen in traces: `prctl(PR_SET_VMA)` and `PR_SET_PTRACER` answer EINVAL, binding a
   `NETLINK_ROUTE` socket answers EINVAL (Firefox's link-state service gives up), `rseq` and `clone3` answer ENOSYS.
7. A window on the desktop. Firefox now goes on a card: `make debian-firefox-pkgs` packs `debian-firefox`
   (60 + 164 + 58 MiB; the 171 MiB `libxul.so` part is listed in `pool/index-large`) and a `firefox` app, the
   Launchpad's Firefox, which makes a profile in `~/.mozilla/firefox/bramble` with the quiet `user.js` and starts
   `firefox-esr` with `MOZ_ENABLE_WAYLAND=1` and `GDK_BACKEND=wayland`. `make debian-repo` signs them into a local
   repository and `make preinstall PREINSTALL_LOCAL=build/debian/repo` adds them to `bramble-packages.cpio`.
   `make test-firefox-desktop BOARD=pi3 GPU=sim` seeds them from a card image (about 7 minutes for 13 packages),
   opens Firefox from the Launchpad and waits for its window. On the Pi 3 it does not get there: the parent, Socket,
   RDD and WebExtensions processes start, Firefox connects to the Wayland bridge, binds its
   globals, reads the output and makes its toplevel `nsWindow` and a `wl_surface`, but never sends
   `xdg_surface.get_toplevel`, and no Web Content process starts. The same stall happens headless on the Pi 3
   (`--headless --screenshot` fetches the page within 35 seconds, then writes nothing for 15 minutes), while
   virt takes the screenshot in about a minute, so the stall is not in the Wayland bridge. While it waits the
   processes keep polling (`clock_gettime`, `epoll_pwait`, `read` and `recvmsg` lead the call counts) with little
   CPU each, and memory is not short (about 260 MiB in use of 960). Finding what the parent waits for is next.

## Thunderbird

Thunderbird 140.12.0 ESR for the Dell (amd64) is Debian's own build, unmodified. `make BOARD=wyse DEBIAN_ARCH=amd64
debian-thunderbird-pkgs debian-repo` builds and signs it, and `pkg install thunderbird` brings `debian-base` and
`debian-gtk` along. It needed no kernel change. The arm64 packages were not built.

- **Libraries shared with Firefox.** Both programs need libasound, libevent, NSPR, libvpx and libX11-xcb, which
  neither `debian-base` nor `debian-gtk` has, and `pkg` gives every file one owner: the second program could not have
  been installed. `debroot.py apart` moves Thunderbird's copies into `/usr/lib/thunderbird`, where the launcher's
  `LD_LIBRARY_PATH` finds them, and notes in `thunderbird.apart` which Debian package each came from, so the
  `.sources` file stays complete. Firefox's published packages do not change. The cost is a second copy of
  those libraries in memory when both programs run.
- **Left out** (`sdk/debian/thunderbird.list`): `x11-utils`, which would bring about 200 MB of Mesa and LLVM for a
  crash dialog, and the dictionary and Emacs helper scripts. The US English dictionary is in.
- **Settings** (`sdk/debian/thunderbird-prefs.js`, defaults that a user can change): software drawing, one content
  process, no telemetry, no start page, and the session written every ten minutes, not every few seconds.
- **The launcher** makes `~/.thunderbird/bramble` (mode 0700), sets the environment and becomes Thunderbird; there is
  no extra process and nothing waits.
- **Web links** in a letter open in Firefox when it is installed (`thunderbird-firefox.desktop`). A user's own
  `~/.config/mimeapps.list` wins.

Measured in the emulated Dell (QEMU without hardware virtualisation, 4 cores, 2 GiB), so the seconds are far
from a real machine's: 21 to 35 s from the click to the first window, 10 to 16 s the second time; about 450 MiB more in use
with the inbox open; the longest core 0 pass while it starts 20 to 52 ms the first time and 8 to 15 ms the second, nearly
all of it the window server; core 0 1.9 to 3.8 % busy with the window open and idle.

What does not work:

- A link clicked while Firefox is already open shows "Firefox is already running, but is not responding": the
  second Firefox does not reach the first, probably for want of D-Bus. The Dock also shows a Firefox opened this way as "Wayland".
- No desktop notifications (no D-Bus). Sound is untested, and the ALSA plug-in files are left to Firefox's package.
- Not run on the real Dell.

## Tests

| Test | Boards | What |
|---|---|---|
| `make test-glibc` | virt, then pi3 | zsh runs Debian `ls`; bash arrays and arithmetic; python3 with json, hashlib, sqlite3, threads and subprocess; perl with POSIX; `git init`, `add`, `commit` and `cat-file`; curl to the host; locales (Polish month names, grouping) and iconv; `dpkg-query`; then `gtest` (77 checks: auxv, the calls above, getdents, TLS, threads, signals, /proc, NSS, locale, iconv, `system`, `popen`, glibc to musl and back, memory) and `gexcept` (7 checks: C++ exceptions across a shared library and threads, `thread_local` destructors) |
| `make test-glibc-pkg BOARD=pi3` | pi3 | a signed local repository with `debian-base`; `pkg install` onto a 2 GiB card image, links appear, bash and python3 run from the card, `pkg verify`, `pkg remove` takes the links away |
| `make test-glibc-firefox BOARD=virt` | virt | Firefox ESR's version, then a headless screenshot of a page from the host, checked for its colours and text (see above) |
| `make test-seccomp-firefox BOARD=virt` | virt | the same with Firefox's content sandbox on: the screenshot, and its child processes seen with `Seccomp: 2` in `/proc/PID/status` while it runs |
| `make test-firefox-desktop BOARD=pi3 GPU=sim` | pi3 | seeds `debian-base`, `debian-gtk`, `debian-firefox` and the `firefox` app from a signed local repository on a card image, opens Firefox from the Launchpad, waits for its Wayland window and a page from the host drawn in it (fails on the Pi 3, see above) |
| `make test-glibc-gui BOARD=pi3 GPU=sim` | pi3 | logs in on the desktop, starts `gtk3-demo` with `GDK_BACKEND=wayland` from the Terminal, waits for the Wayland client and its window, checks a screenshot for the window's light and dark areas and colours, closes it with ⌘W |
| `make BOARD=wyse DEBIAN_ARCH=amd64 test-wyse-thunderbird` | wyse | installs `thunderbird` from a signed local repository, opens it from the Launchpad, and does a person's mail against a provider the script plays (`scripts/mailhost.py`); then Firefox beside it. `test-wyse-thunderbird-stick` does the building alone |

On pi3 the test tree is cut to 207 MiB (no locale sources, Python's test suite, zoneinfo) to stay under the
memory QEMU's Pi 3 loader leaves for an initramfs, and the network is a USB adapter.

## On hardware

1. Build the packages (`make debian-pkgs`) and add `build/debian/pkg/recipes` to a repository with
   `scripts/pkgrepo.py build`; point the Pi at it with `pkg repo URL KEY`.
2. `sudo pkg install debian-base`. Expect, for each of the four parts:
   ```
   debian-base needs debian-base-1.
   Downloading debian-base-1 13.8 (60.0 MB)... verified.
   Installed debian-base-1 13.8. (386 files in /usr)
   ```
   then `ls -l /usr/compat/debian/bin` shows `bin -> usr/bin`.
3. In Terminal: `/usr/compat/debian/usr/bin/bash -c 'echo $BASH_VERSION'` prints `5.2.37(1)-release`, and
   `/usr/compat/debian/usr/bin/python3 -c 'print(6*7)'` prints `42`. No `unknown system call` or `crashed` line
   should appear on the serial console.
4. `sudo pkg install debian-gtk`, then start `gtk3-demo` as in [Using it](#using-it): an 800 by 600 window
   titled "Application Class" opens on the desktop, with GTK's own header bar inside Bramble's frame and
   `Gtk3-demo` in the menu bar. ⌘W closes it and the program ends.
5. `pkg verify` ends with `ok` for each package. `sudo pkg remove debian-gtk debian-base` takes the links away
   (`ls /usr/compat/debian/bin` then fails); the parts (`debian-base-1` and so on) stay installed until they are
   removed by name too.

## Untested and limits

- Nothing here was run on a real Pi; the tests use QEMU's virt and raspi3b machines. Pi 4 and Pi 5 builds pass
  clippy but were not booted with the tree.
- Only Debian 13 arm64 was used. Ubuntu and Raspberry Pi OS programs use the same ABI and loader path and should
  work with a tree built from their archives (`--mirror`, `--suite`; `debroot.py` reads only the `main`
  component), but that was not tried. Raspberry Pi OS's
  32-bit (armhf) programs cannot run: Bramble is 64-bit only.
- Fixed-address (ET_EXEC) programs do not load, as above; Debian builds almost everything as PIE.
- `curl` and `git` over HTTPS are not in the tests (only HTTP to the host); Firefox reached HTTPS and HTTP/2
  servers in a manual run with the default profile.
- GTK from the installed packages was not started: the GUI test uses the `gui` tree in the initramfs, and the
  package test installs `debian-base` only. Installing both packages gives the `gtk` tree but for the four files
  listed under Packages.
- glibc programs see Bramble's users and groups through `/etc/passwd` and `/etc/group`; there is no `nscd`,
  `systemd` or D-Bus.
- 32-bit system call arguments are read as Linux does only where a program was seen to pass junk in the
  upper half (`memfd_create`); other calls still check all 64 bits.
