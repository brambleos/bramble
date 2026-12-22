# Ports

Programs Bramble does not write itself. Each port is a directory with a `build.sh` that fetches an
upstream release, checks it against a SHA-256 pinned in the script, cross-builds it for
`aarch64-unknown-linux-musl` with `eval "$(bramble-app env)"` and packs the result as `.app` files.
`make archivers` runs the archive ports in the order they need, `make textports` the command-line
tools and `make devports` the editors and developer tools below; `make dropbear`, `make nano` and
`make devtools` build the others.

Every port takes the same four arguments, which is how the Makefile calls them:

```sh
sh sdk/ports/tar/build.sh build/ports target/.../bramble-app target/.../pack build/apps
#                         work dir    tool wrapper          pack tool       output
```

`build/ports/dist/<sha256>/<file>` is the download cache: a file lives under the directory named
after its own digest, so a second mirror can supply it under a different name and a changed digest in
`build.sh` forces a fresh fetch instead of a confusing mismatch. `sdk/ports/fetch.sh` holds that, and
the `.built` stamp that keeps a warm `make archivers` from rebuilding anything.

## The archive set

| port | builds | version | licence |
|---|---|---|---|
| `zlib` | `libz.a` for the two ports below, no app | 1.4 | zlib licence, `zlib/LICENSE` |
| `tar` | `tar.app` | GNU tar 1.35 | GPL-3 (`COPYING` in the tarball) |
| `zip` | `zip.app`, `unzip.app` | Info-ZIP 3.0 and 6.0 | Info-ZIP, `zip/LICENSE`, `zip/LICENSE.unzip` |
| `gzip` | `gzip.app` | GNU gzip 1.15 | GPL-3 (`COPYING` in the tarball) |
| `libarchive` | `bsdtar.app`, `bsdcpio.app`, `bsdunzip.app` | 3.8.11 | BSD-2-Clause, `libarchive/COPYING` |

Binary-only redistribution of the zlib, Info-ZIP and BSD ports is allowed and the notices above are
the texts that have to travel with them. GNU tar and GNU gzip are GPL-3, so anyone given the `.app`
must also be able to get the source: the pinned digest, the URL and `build.sh` are the whole
instruction set, and they are in this directory, next to the app they describe. Anyone publishing
these apps elsewhere (a package repository, a card image) has to make the matching tarballs available
the same way.

`make test-pkg` publishes these apps into a throwaway repository, installs them on a running Bramble
and uses them on each other. It is the check that says whether a port works, and it is written to fail
loudly: every step is judged on its exit status, not on a word that might have come from the echoed
command line.

## The command-line tools

`make textports` (or `make awk`, `make toybox` and so on) builds these into `build/apps`, and
`make card-apps` puts them on the card beside nano. Each one is a separate `.app`, because the shell
finds a command by looking for `NAME.app`; a shell built-in of the same name always wins.

| port | builds | version | licence |
|---|---|---|---|
| `awk` | `awk.app` | onetrue-awk (BWK awk) 20261106 | MIT-style Lucent licence, `awk/LICENSE` |
| `toybox` | `sed.app`, `xargs.app`, `diff.app`, `patch.app`, `strings.app`, `split.app`, `truncate.app`, `mktemp.app`, `install.app`, `cpio.app`, `dd.app`, `chown.app`, `chgrp.app`, `sha1sum.app`, `dos2unix.app`, `unix2dos.app`, `fmt.app`, `tsort.app`, `uuencode.app`, `uudecode.app`, `base32.app`, `link.app`, `unlink.app`, `iconv.app`, `getconf.app`, `uuidgen.app`, `pgrep.app`, `pkill.app`, `kill.app`, `killall.app`, `time.app`, `timeout.app`, `watch.app`, `nohup.app`, `setsid.app`, `nc.app` | toybox 0.8.15 | 0BSD, `toybox/LICENSE` |
| `less` | `less.app` | less 710 | Less License (the non-GPL half of its dual licence), `less/LICENSE`; ncurses 6.6 linked in, MIT-X11, `less/COPYING.ncurses` |
| `bc` | `bc.app`, `dc.app` | Gavin Howard's bc 7.0.3 | BSD-2-Clause, `bc/LICENSE.md` |
| `bzip2` | `bzip2.app`, `bunzip2.app`, `bzcat.app` | bzip2 1.0.8 | bzip2 licence (BSD-style), `bzip2/LICENSE` |
| `xz` | `xz.app`, `unxz.app`, `xzcat.app` | XZ Utils 5.8.5 | 0BSD, `xz/COPYING`, `xz/COPYING.0BSD` |
| `mandoc` | `man.app`, `apropos.app`, `whatis.app`, `makewhatis.app`, `mandoc.app` | mandoc 1.14.6 | ISC, `mandoc/LICENSE`; zlib linked in |
| `tzdata` | `/usr/share/zoneinfo`, no app: zone files compiled on the host with `zic -b slim` | tzcode and tzdata 2026f | public domain, `tzdata/LICENSE` |

Every toybox command is built on its own with `scripts/single.sh`, so it does not care what name it
is started under. The aliases of bzip2, xz and bc are the same binary under another name, which is
how those programs pick their mode. `diff` comes from toybox's pending directory.

Manual pages go in `build/ports/usr/share/man` (shipped as `/usr/share/man`): each port installs
its own upstream pages with `bramble_man` and `bramble_man_alias` from `fetch.sh`, the pages of the
shell's built-in commands and `bramble(7)` and `hier(7)` live in `docs/man`, and
`sdk/ports/mandoc/index.sh` copies those in and builds the `man -k` index, `mandoc.db`, with a host
`makewhatis` (`make man-index`, also run by `make card-apps`). Toybox ships no pages.

The builds step around system calls Bramble does not have yet: toybox copies with read and write
instead of `copy_file_range`, treats `alarm(0)` as nothing to cancel (so `nc` does not ask for a
timer), and `timeout` takes the command's status from `waitpid`, because Bramble's `SIGCHLD` does
not carry it; xz is built without `posix_fadvise`.

`make test-ports BOARD=virt` boots the test kernel with these apps in `/Applications` and runs real
pipelines through them over the serial console.

## Editors and developer tools

| port | builds | version | licence |
|---|---|---|---|
| `ncurses` | `libncursesw.a` for nano, vim and tmux, no app | 6.6 | MIT-style, `ncurses/COPYING` |
| `nano` | `nano.app` | GNU nano 9.3 | GPL-3 (`COPYING` in the tarball) |
| `vim` | `vim.app`, runtime in `/usr/share/vim` | 9.2 | Vim licence, `vim/LICENSE` |
| `lua` | `lua.app`, `luac.app` | 5.4.9 | MIT, `lua/LICENSE` |
| `sqlite` | `sqlite3.app` | 3.55.0 | public domain |
| `jq` | `jq.app` | 1.8.2 | MIT, `jq/COPYING`; bundled Oniguruma BSD-2, `jq/COPYING.oniguruma` |
| `make` | `make.app` | GNU make 4.4.1 | GPL-3 (`COPYING` in the tarball) |
| `git` | `git.app`, `/usr/libexec/git-core`, templates; `package.sh` makes the `git` package | 2.56.1 | GPL-2 (`COPYING` in the tarball), zlib `zlib/LICENSE` |
| `libevent` | `libevent.a` for tmux, no app | 2.1.13-stable | BSD-3-Clause, `libevent/LICENSE` |
| `tmux` | `tmux.app` | 3.8a | ISC, `tmux/COPYING` |

The ports share one work directory, `build/ports`, so ncurses is built once. Data the programs look
for under `/usr` is collected in `build/ports/usr` and goes into the initrd as `usr/`, on the card and in
the simulator. `card-apps` puts every port here except tmux and git on the card. Git goes out as the
package `git` instead (`make gitpkg`): `package.sh` runs `build.sh` in `build/gitpkg` and packs
`usr/bin/git` with the helpers git starts from `/usr/libexec/git-core` (`git-upload-pack`,
`git-receive-pack`, `git-upload-archive`), which are a small launcher, `dashed.c`, that runs
`/usr/bin/git` with the subcommand, since packages carry no symbolic links. Keep the git and
git-manpages tarballs from `build/gitpkg/dist` with each published version. `compat/` holds two small
shims linked into the apps that need them: `timer.c` gives vim `timer_create` on a thread, and
`shcwd.c` makes `sh -c` and the `/bin` builtins run in the caller's folder instead of home.
sqlite uses the standard `unix` VFS with POSIX record locks and a shared `-shm` mapping, so WAL
mode works across processes, and vim ships `/usr/share/vim/vimrc` so filters use pipes and plain `>`.

`make test-ports2 BOARD=virt` boots Bramble with these apps (and the native gcc when `make devtools`
has been run) and uses each one: vim edits and saves a file, lua runs a script, sqlite3 writes a
database, jq filters JSON, make builds a C program with gcc, git commits, merges and clones.

## Debuggers

| port | builds | version | licence |
|---|---|---|---|
| `strace` | `strace.app`, `strace(1)` | 7.3 | LGPL-2.1-or-later (`COPYING` in the tarball) |
| `gdb` | `gdb.app`, `gdb(1)`, syscall names in `/usr/share/gdb` | GNU gdb 17.2 | GPL-3 (`COPYING` in the tarball, copied to `/usr/share/gdb`); GMP 6.3.0 and MPFR 4.2.2 linked in, LGPL-3 |

Both run on the kernel's `ptrace`, and gdb also reads the ELF core files Bramble writes to `/cores`
when a program dies of a signal such as SIGSEGV. Cores are off by default, as on macOS: `ulimit -c
unlimited` in a shell turns them on for the commands it starts afterwards, and a program can raise its
own `RLIMIT_CORE`. `core(5)` describes the file and which memory goes in it. Each port has a `sources` file listing the tarballs it was built from (SHA-256,
file, URL); those are the sources to publish next to the apps, since gdb is GPL-3 and GMP, MPFR and
strace are LGPL. The build keeps each one in `build/ports/dist`, in a folder named after its
SHA-256. Nothing is published yet.

The builds change a few defaults with `sed`, each checked after it runs:

- gdb starts programs directly rather than through `/bin/sh`, which is Bramble's built-in shell. It
  reads and writes memory with `PTRACE_PEEKDATA`/`POKEDATA`, and does not warn that
  `/proc/PID/mem` and `/proc/PID/task` are missing. It is also built with `__STDC_ISO_10646__`
  defined, which zig's clang leaves out, so it uses musl's `iconv` rather than its one-charset
  fallback, and it does not run `iconv -l` to list the character sets.
- strace attaches with `PTRACE_ATTACH`, not `PTRACE_SEIZE`. Its seize start-up waits for a child that
  stopped itself with SIGSTOP, and Bramble has no stop signals yet. The kernel does support
  `PTRACE_SEIZE`; `scripts/debug-test.py` checks it with its own program.

`make test-debug BOARD=virt` builds small C programs with `-g` and boots Bramble with them. It checks
the following:

- strace shows a program's system calls, and `strace -f` follows a fork through execve.
- gdb breaks, runs, steps, prints and shows a backtrace.
- gdb attaches to a running process and detaches.
- gdb reads a core dump's backtrace and variables.
- gdb lists the dynamic linker and a shared library, found through `AT_BASE` and the linker's
  `r_debug`, and breaks and shows a backtrace in the library, live and from a core.
- A user who is not root cannot attach to another user's process.
- A test program exercises each ptrace request directly.

## The shell

| port | builds | version | licence |
|---|---|---|---|
| `zsh` | `/usr/bin/zsh`, functions in `/usr/share/zsh`, its manual pages | 5.9.2 | zsh licence (MIT-style), `/usr/share/licenses/zsh/LICENCE`; ncurses 6.6 linked in, `/usr/share/licenses/zsh/COPYING.ncurses` |

zsh is part of the base system rather than an app: `make zsh` and `make card-apps` build it into
`build/ports/usr` with its modules linked in, and at boot the kernel makes `/bin/sh` and `/bin/zsh`
links to it. It is every account's login shell (`chsh -s` changes that), the shell of Terminal windows
and ssh sessions, and `/bin/sh` for `sh -c`, `system()`, `popen()` and `#!/bin/sh` scripts, emulating
sh under that name. `/etc/zshrc` and `/etc/zprofile` follow macOS's. The kernel's own commands stay
reachable as `/bin/NAME`, and the serial console keeps the built-in shell. `/bin` also links to every
command-line app in `/Packages` and `/Applications`, remade after the card's packages are put back at
start-up, whenever a drive comes or goes, and after each `pkg` command, so `command -v`, `which` and
configure scripts find the ports, and `pkg remove` takes the link away. Tool packages put their
commands in `/usr/bin`. Shells get a `PATH` with `/usr/bin`, `/bin`, `/Packages` and `/Applications`
(login shells from `/etc/zprofile`, `ssh host COMMAND` from dropbear), and launchd jobs get
`/bin:/usr/bin`, which reaches the same commands through the links. The kernel shell's `which` and
`type` name installed programs as well as its own commands. `make test-appfix` checks installed
commands by name in zsh, `/bin/sh`, the kernel shell, `env`, `execvp` and `posix_spawnp`, over ssh,
in launchd jobs and in the Terminal app, after a restart and after `pkg remove`. Here-documents go
through a pipe rather than a temporary file, because a file deleted while it is open loses its
contents on Bramble.
`make test-zsh BOARD=virt` checks it over the serial console and in a pty, then in the Terminal app
on the simulated GPU, with screenshots in `build/zsh-shots`.

## What the ports cannot do yet

- `tar -z`, `-j`, `-J`: GNU tar forks `/bin/sh` to run the compressor; inside an app the shell starts
  and the compressor never does, and tar dies on a broken pipe. Compress with `gzip -f`, or let
  `bsdtar` pick its filter from the file name — libarchive links its own gzip and starts nothing.
- `tar tf /tmp/x.tar` on a file another program wrote there: the file exists and is not empty, and GNU
  tar reads the name and prints nothing. The same archive unpacked under `/root` lists correctly.
- tmux builds but cannot start its server: it needs `AF_UNIX` sockets bound to a path and passes
  descriptors with `SCM_RIGHTS`, and `mkdir` ignores the mode it asks for.
- `git clone` over ssh has not been tried. From a path it works now that `sh -c` is zsh.
- `/usr` from `bramble-devtools.cpio` replaces the initrd's `/usr` on a card, so with the developer
  tools mounted vim has no runtime files and git no templates.
- The serial console is `TERM=dumb`; run `vim -T xterm` there.
- bzip2 and xz are now ported as commands, but libarchive and `unzip` are still built without them,
  so libarchive reports those filters as unavailable; lz4 and zstd are not ported at all.
- In the serial console's built-in shell, piped input and `<` never reach an app:
  `printf 'a b\n' | awk '{print $2}'` leaves awk reading the keyboard, and `> file` gives the app a
  terminal on stdout, so `xz -c f > f.xz` refuses to write. zsh's pipes and redirections are real, so
  run such commands in a Terminal window, over ssh or with `zsh -c '...'`.
- `pgrep`, `pkill` and `killall` find no processes, and `kill` can only reach processes its own app
  started: the shell's own jobs live in other process groups.
- `truncate` can shorten a file but not grow one on the RAM filesystem, `link` works only on disks,
  and files are created 0644 whatever mode is asked for, so `install -m 600` and `mktemp` need a
  `chmod` afterwards.
- `nc -w` has no timer to fire, and `xz -9` uses a smaller dictionary than on Linux: an app gets at
  most 256 MiB, so xz's default compression limit is set to 192 MiB and it shrinks the dictionary
  quietly to fit (`-v` says by how much). Archives are still standard `.xz`.
- `gdb -p` and `strace -p` reach only processes started by the same shell command. Bramble runs
  each command's processes on their own, so a program has to start both the target and the debugger
  (`user/linux/cdebug/attach.c` does). Bramble has no `/proc/PID/task`, so `gdb -p` attaches to
  the thread it is given and not to that process's other threads. gdb has no hardware
  breakpoints or watchpoints, so `watch` single-steps the program. A traced program that receives SIGSTOP is stopped for the tracer, but
  an untraced one ignores it.
- Nothing here has been run on hardware. Every check is an aarch64 binary under QEMU.

The Info-ZIP downloads come from a mirror rather than from `info-zip.org`, which does not serve a
matching certificate today; `zip/README.md` explains why that is safe, and every other release is
fetched from its own announced location.

## Libraries

`make libs` builds the static libraries a later browser port expects from the system, each as a
package of files for `pkg` (`build/libs/pkg/NAME.pkg`, with `NAME.version` beside it). The ports
share `lib.sh`: each one installs into its own stage with `DESTDIR`, the stage is checked (aarch64
objects, no build paths in `.pc` files or headers, debug info stripped) and packed with
`pack --kind files`, and is then merged into `build/libs/root` for the ports after it.

| package | version | licence | depends on |
|---|---|---|---|
| `zlib` | 1.4 | zlib | |
| `libffi` | 3.8.3 | MIT | |
| `expat` | 2.11.0 | MIT | |
| `libpng` | 1.6.59 | libpng (PNG Reference Library License v2) | zlib |
| `libjpeg-turbo` | 3.2.1 | IJG, BSD-3-Clause and zlib | |
| `freetype` | 2.15.0 | FreeType License (FTL), chosen over its GPLv2 option | zlib, libpng |
| `fontconfig` | 2.18.4 | MIT-style (`COPYING`) | freetype, expat |
| `harfbuzz` | 15.2.0 | MIT ("Old MIT") | freetype |
| `libwebp` | 1.6.0 | BSD-3-Clause, with Google's patent grant | |
| `libuuid` | 2.42.4 (util-linux) | BSD-3-Clause | |
| `openssl` | 3.5.10 | Apache-2.0 | |

All of them are permissive, and each package carries its licence texts in
`/usr/share/licenses/NAME`. harfbuzz is C++ inside, built without exceptions or RTTI, and the port
refuses an archive that needs a C++ runtime, so plain C programs link it. fontconfig looks for its
configuration in `/usr/share/fontconfig/fonts.conf` and for fonts in `/System/Library/Fonts`.

A package of files is a `BRAMBLE` container like an app, header version 2, whose manifest says
`kind = files` and may say `depends = a, b`, followed by a list of `MODE SIZE usr/PATH` lines and
the file contents. `pkg install` installs the dependencies first, refuses a file that is already
there unless the same package put it there, keeps the package as `/Packages/NAME.pkg` and writes
the files under `/usr`, recording which files it owns and what it needs in `/Packages/NAME.list`:
headers in `/usr/include`, `.a` and `.pc` files in `/usr/lib` and
`/usr/lib/pkgconfig`, so the native gcc finds them with no flags beyond `-l` and the subdirectory
some libraries use (`-I/usr/include/freetype2`, `-I/usr/include/harfbuzz`). `pkg upgrade` removes
the files a new version no longer has, `pkg verify` compares every file with the package, and
`pkg remove` refuses while another installed package depends on it, then deletes the files and the
folders they leave empty. Because the list is kept apart from the package, a damaged
`/Packages/NAME.pkg` is repaired by `pkg install NAME` and still removed cleanly, an upgrade that
stops half way is finished by running it again, and an upgrade that would make two packages need
each other is refused. A Bramble kernel from before this format reads the same index and refuses
these packages on `pkg install` with "format version 2 is not supported", installing nothing. On a
card that carries `bramble-devtools.cpio`, `/usr` is that read-only archive, so `pkg` stops at the
first file with "is read-only here" and takes back what it wrote; until the archive can take
files on top, the packages install only where `/usr` is in memory or on the card's store.

`make test-libs BOARD=virt` (after `make devtools`) serves the packages from a throwaway signed
repository, installs them under QEMU, builds a C program against each library with the native gcc
and runs it, then removes them all and checks `/usr` is as it was.

### Tools

`make tools` builds the programs native builds on Bramble use, as packages of files in
`build/tools/pkg`, and `make test-tools BOARD=virt` installs them under QEMU and uses them there.

| package | version | licence | installs | state |
|---|---|---|---|---|
| `pkgconf` | 3.0.11 | ISC-style | `/usr/bin/pkgconf`, `/usr/bin/pkg-config` | works, published |
| `python3` | 3.15.3 | PSF-2.0 | `/usr/bin/python3`, `/usr/lib/python3.15` | works, published |
| `ninja` | 1.13.2 | Apache-2.0 | `/usr/bin/ninja` | reads and plans builds, cannot run them |
| `cmake` | 4.5.1 | BSD-3-Clause | `/usr/bin/cmake`, `/usr/share/cmake-4.5` | `cmake -P` scripts only |

Python is one static binary with its extension modules built in (zlib and pyexpat from the
packages above, the hashes, json, select, subprocess support and the rest of the plain C modules),
without ssl, hashlib's OpenSSL, sqlite3, ctypes, curses, readline, dbm, bz2, lzma or zstd, and
with the test suites, IDLE, tkinter and ensurepip left out of the library. It is configured
without `pthread_getattr_np` and without epoll, so the same package runs on kernels from before
9 December 2026, which answer musl's `mremap` stack probes with ENOMEM for ever and have no epoll.
The build-time `sysconfig` data has the build machine's paths replaced with `/usr` ones, and the
expat and zlib licences ship with it because both are linked in.

ninja and cmake run every build command through `/bin/sh -c`, and a program started from the
shell has only the home permission, so starting `/bin/sh` is refused (`posix_spawn: Permission
denied`); Python's `subprocess` with `shell=True` is refused the same way. cmake's configure step
also stopped on `/proc/meminfo`, `clock_getres` and epoll; the kernel has the last two now. Until those change the two are not
published. perl is not ported: its Configure has to run test programs on the target, and gn has no
release tarballs.

### The sysroot

`make sysroot` puts musl (headers, `libc.a`, `libc.so` and the start files from `make devtools`) and every
library above into `build/sysroot/usr`. That is the tree a cross build on the host compiles
against, the same files a Bramble with the packages installed has in `/usr`:

```sh
S=$PWD/build/sysroot
eval "$(target/pack/aarch64-apple-darwin/release/bramble-app env)"
export PKG_CONFIG_SYSROOT_DIR=$S PKG_CONFIG_LIBDIR=$S/usr/lib/pkgconfig PKG_CONFIG_PATH=
$CC $(pkg-config --cflags harfbuzz fontconfig) app.c $(pkg-config --static --libs harfbuzz fontconfig) -o app
```

`$CC` is the SDK's `zig cc -target aarch64-linux-musl -fPIE -pie`: it brings its own musl and
compiler runtime (fontconfig needs libgcc's long double helpers, which compiler-rt provides) and
takes only the libraries from the sysroot. Another compiler can use `--sysroot=$S` for musl too,
with an aarch64 linker and compiler runtime of its own. Static PIE is the default; `$CC -dynamic`
links against `libc.so` and the shared libraries named with `-l`, and `$CC -shared` builds a
shared library with `-fPIC`. Bramble loads libraries only from `/lib`, `/usr/lib` and the
program's own folder.

## Media libraries

`make media-libs` (after `make libs`, which it runs first) builds the libraries a port of VLC 3
needs, the same way and into the same places: `build/libs/pkg/NAME.pkg` and `build/libs/root`.
Each upstream release is pinned by the SHA-256 of its tarball.

| package | version | licence | depends on | tarball SHA-256 |
|---|---|---|---|---|
| `libogg` | 1.3.6 | BSD-3-Clause | | `5c8253428e181840cd20d41f3ca16557a9cc04bad4a3d04cce84808677fa1061` |
| `libvorbis` | 1.3.7 | BSD-3-Clause | libogg | `b33cc4934322bcbf6efcbacf49e3ca01aadbea4114ec9589d1b1e9d20f72954b` |
| `opus` | 1.6.1 | BSD-3-Clause | | `6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1` |
| `flac` | 1.5.0 | BSD-3-Clause (libFLAC only) | libogg | `f2c1c76592a82ffff8413ba3c4a1299b6c7ab06c734dee03fd88630485c2b920` |
| `mpg123` | 1.34.1 | LGPL-2.1 | | `e96ff1978a60511fa2e23c06bcd056d81f57e2a11de7d3dcbbaca71975fcb0ad` |
| `dav1d` | 1.5.5 | BSD-2-Clause | | `ca96b1d0ba3f01f55de7231d775892b64994ba061aaeeaaa4f662a390b3abf9e` |
| `fribidi` | 1.0.18 | LGPL-2.1-or-later | | `1de5e8073d035388b71d0b2d452b1da1f8caeea8a7702997b401fe1b6250727f` |
| `libass` | 0.17.5 | ISC | freetype, fribidi, harfbuzz, fontconfig | `2dca25c0e0c837ddf00b52011b3f82cac1e4ddd3ad018227806b0c2288864acc` |
| `libebml` | 1.4.7 | LGPL-2.1-or-later | | `5b08214f929ee54c6187c370f84235fc9d0f2a2258c4d320d68eae6e2bdfd3f7` |
| `libmatroska` | 1.7.2 | LGPL-2.1-or-later | libebml | `f3e4d406daf7f1399962c43940e4a87de089474d5bcfbf2e6ca516e98bb87cfc` |
| `libxml2` | 2.15.4 | MIT | | `98087fd181d9070724f3fbc65c7377db03038eb92bd882374daff44940138821` |
| `liblua` | 5.4.9 | MIT | | `2335b6c582a52654f94612bf10d2f4672805d05329aa6568b1d8cd9e5c6fb8e6` |
| `libdvbpsi` | 1.3.3 | LGPL-2.1-or-later | | `02b5998bcf289cdfbd8757bedd5987e681309b0a25b3ffe6cebae599f7a00112` |
| `libsamplerate` | 0.2.2 | BSD-2-Clause | | `3258da280511d24b49d6b08615bbe824d0cacc9842b0e4caf11c52cf2b043893` |
| `taglib` | 2.3.2 | LGPL-2.1 or MPL-1.1 (bundled utfcpp: BSL-1.0) | zlib | `3ca2d8afaa7f1cf7f6ed10e511ebc368bfacd6dcaa3dbfa690b89e502e8963dc` |
| `ffmpeg` | 8.1.4 | LGPL-2.1-or-later | zlib | `8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac` |

FFmpeg is configured with `--disable-gpl --disable-nonfree --disable-version3`, and the port stops
unless configure reports LGPL 2.1 or later. It has libavcodec, libavformat, libavutil, libswscale
and libswresample with every decoder, demuxer, parser and bitstream filter, NEON and dot-product
code chosen at run time, pthreads, zlib and iconv; there are no programs, no network, no avdevice
or avfilter, and no encoders or muxers, as in VLC's own contrib build without stream output. A
VLC that transcodes or streams would need an FFmpeg with encoders and muxers. dav1d and libass
keep their aarch64 assembly. libass finds fonts through fontconfig, so `/System/Library/Fonts`.

libebml, libmatroska and taglib are C++. The ports compile them with zig against the headers of
Bramble's own gcc (`make devtools`) and its `libstdc++.a`, through `cxx.sh`, so the archives use
the same C++ library as `g++` on Bramble; the port stops if an archive needs libc++ or zig's
sanitizer runtime. dav1d is built with meson, which `hosttools/meson.sh` fetches with ninja on the
host. `liblua` is the Lua 5.4 library alone, with `lua.pc` and `lua5.4.pc`; the `lua` command is a
separate port. libdvbpsi is there because VLC's MPEG-TS demuxer needs it.

There is no pkg-config on Bramble yet, so the native gcc needs the flags spelled out:

| library | gcc flags |
|---|---|
| FFmpeg | `-lavformat -lavcodec -lswscale -lswresample -lavutil -lz -lm -latomic -pthread` |
| Vorbis, Opus, FLAC | `-I/usr/include/opus -lvorbisenc -lvorbisfile -lvorbis -lopus -lFLAC -logg -lm` |
| mpg123, libsamplerate | `-lmpg123 -lsamplerate -lm` |
| dav1d | `-ldav1d -pthread` |
| libass | `-lass -lharfbuzz -lfribidi -lfontconfig -lfreetype -lexpat -lpng16 -lz -lm -pthread` |
| libmatroska (with `g++`) | `-lmatroska -lebml` |
| libxml2 | `-I/usr/include/libxml2 -lxml2 -lm` |
| Lua | `-llua -lm` |
| libdvbpsi | `-ldvbpsi` |
| TagLib (C binding) | `-I/usr/include/taglib -ltag_c -ltag -lz -lstdc++ -lm` |

`make test-media-libs BOARD=virt` (after `make devtools`, with ffmpeg on the host for the test
clips) serves the packages from a throwaway signed repository and installs them under QEMU in three
rounds, each in its own boot: FFmpeg; audio, tags, playlists, Lua and TS tables; AV1, subtitles and
Matroska. A Bramble without a writable card keeps both the packages and their files in its 64 MiB
of memory storage, so the whole set does not fit at once (FFmpeg's test program alone is 13 MB),
and the test kernel ends its session after 90 seconds. In each round it builds programs with the
native gcc that decode, encode, render or parse test media made on the host, compares the decoded
video with the host's FFmpeg, then removes the packages and checks `/usr` is as it was.

The source tarballs of the LGPL packages (mpg123, fribidi, libebml, libmatroska, libdvbpsi, taglib
and ffmpeg) are published with their build scripts in the repository's `pool/src`.

Two of these ports also build a program with OSS sound output (/dev/dsp, see `docs/audio.md`),
from a second copy of the same tarball so the library package stays as it was:
`build/libs/pkg/mpg123.app` (`mpg123 -o oss FILE`, with OSS as its default output) and
`build/libs/pkg/ffmpeg.app` (`ffmpeg -i FILE -f oss /dev/dsp`; LGPL, no network, PCM, FLAC and
WAV encoders and muxers only, no other input or output devices). Both are LGPL-2.1, so the same
tarballs go with them. The configure step stops if the toolchain's `sys/soundcard.h` is not found,
so the programs cannot silently lose OSS. `make test-oss BOARD=virt` plays through mpg123's and,
when it is built, ffmpeg's OSS output.

## OpenGL and Vulkan

`make gl` (after `make devtools`; it runs `make libs` and `make llvm` first) builds Mesa 26.3.1 into
`build/libs/pkg/mesa.pkg` and `build/libs/root`, so `make gl sysroot` puts it in the sysroot. It
gives EGL for Bramble windows, pbuffers and surfaceless contexts, all static with no `dlopen`. The
package is for gcc on Bramble and draws with v3d on a Pi 4 or Pi 5 GPU, vc4 on a Pi 3B GPU or softpipe: OpenGL ES 2.0 to
3.1 and desktop OpenGL 3.3 (compatibility profile) on softpipe. `build/libs/root` gets a second build on
top, for apps built on the host: llvmpipe as the software driver after the GPU drivers (softpipe with
`GALLIUM_DRIVER=softpipe`), which raises desktop OpenGL to 4.6, and Vulkan 1.4 from lavapipe in `libvulkan.a`. That build carries LLVM and is too large for
a package.

`make llvm` cross-builds LLVM 22.1.8 with only the AArch64 target, for size, in a pinned Alpine
container with Bramble's own gcc (as `sdk/ports/gcc` does), into `build/libs/llvm`. It needs Docker,
like the gcc port, and takes about eight minutes. `sdk/ports/llvm/llvm-config` stands in for LLVM's
own on the host and answers from what the real one printed inside the container, and
`sdk/ports/llvm/static.patch` lets MCJIT start in a static program, where `dlopen(NULL)` fails.

| package | version | licence | tarball SHA-256 |
|---|---|---|---|
| `mesa` | 26.3.1 | MIT (with Apache-2.0 EGL and Vulkan headers and GL registry, BSL-1.0 `threads_posix.c`, BSD-3-Clause SoftFloat) | `4e4e438eac7b840a9383988cbb7c08dad8041da544b9319fc26d319fa7348961` |
| `llvm` (linked into the host build's `libEGL.a` and `libvulkan.a`) | 22.1.8 | Apache-2.0 with LLVM Exceptions, `llvm/LICENSE.TXT` | `922f1817a0df7b1489272d18134ee0087a8b068828f87ac63b9861b1a9965888` |
| `vkcube` (`build/vk/apps/vkcube.app`) | Vulkan-Tools vulkan-sdk-1.4.363.0 | Apache-2.0, `vkcube/LICENSE` | `6cbeb83294434e636a0c78760f1a6dfe3e50c1bab0cffa154603ce73e70508f1` |
| glslang (host tool, not shipped) | 16.7.0 | BSD-3-Clause and others; only `glslangValidator` is built, on the host | `68b6beb0d4575fdac61b0530a46a427993543124f751fd08954048b4bf6ec04e` |

gcc on Bramble links GL with `-lEGL -lGLESv2 -lstdc++ -lm -pthread` (`-lGL` for desktop GL); a
cross build uses the same flags (`-lvulkan` for Vulkan) with Bramble's `libstdc++.a` and `libgcc.a`
by path, since zig reads `-lstdc++` as libc++. The host build needs bison 3, Python's
mako and glslangValidator (lavapipe's built-in compute shaders are GLSL), which
`hosttools/bison.sh`, `hosttools/mako.sh` and `hosttools/glslang.sh` fetch. `make test-gl BOARD=virt`
and `make test-vk BOARD=virt` compare rendered pixels under QEMU, and `docs/gl.md` has the details,
the speed, the demo apps (`sdk/apps/gears`, `make vkcube`) and what GPU acceleration would take.

## Wayland

`make wayland-libs` (it runs `make libs` first) builds the Wayland client side into
`build/libs/pkg` and `build/libs/root`: libwayland's client, server, cursor and `wayland-egl`
libraries, the protocol XML files, libxkbcommon, and SDL2 with its Wayland video backend and its
OSS audio backend, all static with no `dlopen`. A host `wayland-scanner` is built next to them in
`build/libs/wayland-host` (it needs the host's expat). `make wayland-clients` adds the test
clients in `build/wayland/apps`: `wlhello` (`sdk/ports/wayland/clients/wlhello.c`, a small
wl_shm and xdg-shell client) and SDL's `testdraw2` and `testsprite2`. They run under the bridge
described in `docs/wayland.md`.

| package | version | licence | needs | tarball SHA-256 |
|---|---|---|---|---|
| `wayland` | 1.26.0 | MIT (`COPYING`) | libffi | `64176eaa46e4969903e286f8e5ef8331affc17fdf03ac9b58381d2b23162b7a3` |
| `wayland-protocols` | 1.50 | MIT (`COPYING`) | | `4460c20cfcf68b994a5ee206ed15fc19ad312f16c96075186e83b0e3f4aa48a5` |
| `libxkbcommon` | 1.13.3 | MIT (`LICENSE`) | | `b50339154ec5351fe985cfa874cd3367e1e656b2688a1f23f3ed856fbb94d6f2` |
| `sdl2` | 2.32.10 | zlib (`LICENSE.txt`) | wayland, libxkbcommon | `5f5993c530f084535c65a6879e9b26ad441169b3e25d789d83287040a9ca5165` |

SDL2's Wayland backend only draws through EGL, so `sdl2/bramble.patch` and
`sdl2/SDL_waylandframebuffer.c` (zlib, like SDL) give it a wl_shm window framebuffer: SDL's
software renderer and `SDL_GetWindowSurface` draw into shared memory and commit the damaged
rectangles. OpenGL and GLES are off in this build; GL over Wayland is left for later (see
`docs/wayland.md`). OSS is built in and opens `/dev/dsp`; it falls back to the dummy driver when
there is no device. A program links with `pkg-config --static --libs sdl2`, which gives
`-lSDL2 -pthread -lm -lwayland-egl -lwayland-cursor -lwayland-client -lrt -lffi -lxkbcommon`.

## VLC

`make vlc VLC_DEPS=DIR` builds VLC 3.0.24 as one static program, `/usr/bin/vlc`, in a package of
files, `build/vlc/pkg/vlc-bin.pkg`, and the app that opens it from the desktop,
`build/vlc/pkg/vlc.app`. `DIR` holds the media library packages from the repository (ffmpeg,
dav1d, libass, libmatroska, taglib and the rest; the `.app` files from `pool/` will do), which
`scripts/pkgroot.py` unpacks with the libraries above (Mesa and SDL left out, so VLC's GL modules
stay off) into a tree to build against. VLC is built with its plugins static and every plugin is
linked in: each plugin is partly linked on its own with only its entry point left global, the
entry points are renamed after the plugin so the ones that share a name (`flac`, `mp4`, `dummy`
and others) stay apart, and a table of them takes the place of the plugin folder. Qt, X11, ALSA,
PulseAudio, D-Bus, Lua, TLS and the network discovery modules are off. Video goes to the Wayland
bridge through `wl_shm`, and sound to `/dev/dsp` through OSS. `sdk/ports/vlc/bramble.patch` moves
VLC's `xdg-shell` window from the old unstable protocol to the stable `xdg_wm_base`, gives it the
keyboard (through libxkbcommon) and the mouse so VLC's hotkeys work in the window (space pauses,
the arrow keys jump 10 seconds and change the volume, `f` goes full screen, `q` or Ctrl+Q quits),
makes closing the window quit VLC, and adds the OSS 4 definitions musl's `sys/soundcard.h` lacks.
`sdk/ports/vlc/main.c` stands in for `vlc.c`, which waits for signals with `sigwait`; it starts the
hotkeys interface as `vlc.c` does.

The `vlc` app (`sdk/ports/vlc/launcher`, titled VLC in the Launchpad) opens the same files as
Player and starts `vlc` on the file it is given. Started from the Launchpad with no file it shows
Player's open panel, titled "Open a file with VLC". It needs `vlc-bin`, so `pkg install vlc` brings
both. Player stays the default for those files: when the user has not chosen, the desktop and
Files prefer an app in `/System/Applications` or `/Applications` to one in `/Packages`; VLC is in
Files' Open With list.

`make test-vlc BOARD=virt VLC_DEPS=DIR` installs both under QEMU from a throwaway repository, lists
the modules, decodes FLAC and Opus to WAV files with `--aout afile`, plays FLAC to `/dev/dsp`,
decodes H.264 in Matroska and AV1 in MP4 to PNG frames with the scene filter, checking the colours,
and removes them again. `make test-vlc-display BOARD=pi3 GPU=sim VLC_DEPS=DIR` opens VLC from the
Launchpad, plays a clip from the open panel in a window through the Wayland bridge, and checks
space, Right, `f` and `q` from screenshots in `build/vlc-shots`. In full screen the picture sits
at the top left of the window with white beside it: VLC 3's `wl_shm` output moves it with buffer
offsets, which the bridge does not use. Without a `fonts.conf`,
fontconfig complains when the text renderer starts. `vlc-bin` is 30 MB. VLC is GPL-2.0-or-later
and links FFmpeg (LGPL) and the libraries above; `vlc-bin` carries all their licences in
`/usr/share/licenses/vlc-bin`. Neither is on card images.

## Network tools

`make nettools` builds these as packages of files in `build/repo-ports`, each command in `usr/bin` as
an app with the `network` permission, with its man page and licence. `net.sh` holds the shared
packing steps.

| package | port | version | licence | installs |
|---|---|---|---|---|
| `traceroute` | `traceroute` | toybox 0.8.15 | 0BSD, `traceroute/LICENSE` | `traceroute` (root: raw ICMP socket) |
| `netcat` | `netcat` | Debian netcat-openbsd 1.239 | BSD-3/BSD-2, `netcat/LICENSE` | `nc` |
| `drill` | `ldns` | ldns 1.9.2 | BSD-3-Clause, `ldns/LICENSE` | `drill` |
| `iperf3` | `iperf3` | 3.22.1 | BSD-3-Clause, `iperf3/LICENSE` | `iperf3` |
| `curl` | `curl` | 8.24.0 | curl, `curl/LICENSE`; CA list MPL-2.0 | `curl`, `/usr/share/curl/cacert.pem` |

The package is called `netcat` because toybox's `nc` is already on the card as `/Applications/nc.app`;
the package's `nc` comes first on zsh's path. netcat builds from the Debian tarballs with their
patches and a small `compat/` for `strtonum`, `arc4random_uniform`, `readpassphrase` and
`b64_ntop`. drill and curl link the static OpenSSL from `make libs`; curl is built without
libidn, nghttp2, brotli and zstd, and its CA list is the 3 December 2026 Mozilla bundle from
curl.se. Its manual is `/usr/share/curl/curl.1` and `curl --manual`, because `curl(1)` belongs to
the shell's own curl, and `pkg` will not replace a file it did not install. iperf3 is built
without OpenSSL and SCTP; its retransmission and congestion window columns come from the kernel's
`TCP_INFO`. All five are permissively licensed, so no source has to be kept with them. Left out:
whois (only GPL release tarballs), wget (GPL-3, and curl covers it), tcpdump and arping (they need
`AF_PACKET` and libpcap's memory-mapped ring) and mtr (GPL, and more of the raw socket API). `make test-nettools BOARD=virt` installs them with `git` from a
signed local mirror and checks traceroute (ICMP and UDP) through two simulated routers and to the
gateway, nc over loopback, to and from the Mac and against a refused and an open UDP port, drill
against a test DNS server and 10.0.2.3, iperf3 over loopback, curl over HTTP and HTTPS, and git.

## Office and pictures

`make artcraft BOARD=wyse` builds WordCraft 0.21.0, GridCraft 0.20.0, DeckCraft 0.20.0, PhotoCraft
0.24.6, PdfCraft 0.23.1 and VectorCraft 0.25.3 of the ArtCraft suite (MIT or Apache-2.0) as packages in `build/x86_64/repo-ports`, two for
each: the small program the Launchpad starts and the library with the program itself.
[artcraft/README.md](artcraft/README.md) says why, how they draw without a graphics driver and how to
move to a new version. `ARTCRAFT_APPS=wordcraft` builds one of them.

## OpenSSH

`make opensshpkg` builds these packages of files in `build/repo-ports` from `sdk/ports/openssh`,
each from a tarball checked against a pinned SHA-256.

| package | script | version | licence | installs |
|---|---|---|---|---|
| `openssh` | `build.sh` | OpenSSH portable 10.6p2 | BSD-style, `LICENCE`; OpenSSL Apache-2.0; zlib | `ssh`, `scp`, `sftp`, `ssh-agent`, `ssh-add`, `ssh-keygen`, `ssh-keyscan`, `ssh-copy-id`, `/usr/libexec/sftp-server`, `/usr/etc/ssh/ssh_config` |
| `rsync` | `rsync.sh` | 3.5.2 | GPL-3.0-or-later | `rsync` |
| `autossh` | `autossh.sh` | 1.4g (package 1.4.7) | BSD-style | `autossh` |
| `sshpass` | `sshpass.sh` | 1.10 | GPL-2.0-or-later | `sshpass` |

The OpenSSH programs are dynamic, on the base system's `/lib/ld-musl-aarch64.so.1`, and share
`/usr/lib/openssh/libcrypto.so.3`: the static OpenSSL 3.5.10 from `make libs` linked into one
library that exports only the 171 functions they call. The package is 8.1 MiB, where programs
each with OpenSSL linked in come to 28 MB. The library is private to OpenSSH, so it does not
clash with webkit-libs' `/usr/lib/libcrypto.so.3`. RSA, ECDSA and Ed25519 keys work; FIDO security
keys (libfido2 and hidraw), PKCS#11, ldns and libedit are left out, and so are `sshd` and
`ssh-keysign`, as Dropbear is the server. Keys, `known_hosts` and the agent's socket are in `~/.ssh`.
`bramble.patch` makes `ssh-copy-id` run in zsh's sh emulation, whose `getopts` moves `OPTIND` later
than other shells, and keeps the commands it runs on the far side from reading the key meant for
`cat`. Dropbear runs `/usr/libexec/sftp-server` for the sftp subsystem (`SFTPSERVER_PATH` in
`dropbear/localoptions.h`), so `scp` and `sftp` from a Mac work once openssh is installed; without it
Dropbear starts as before and sftp ends with an error. rsync is static, without OpenSSL, xxhash,
zstd and lz4, with its own popt and zlib. rsync and sshpass are GPL, so their tarballs stay in
`build/ports/dist`. mosh is left out: it needs protobuf and abseil. `make test-openssh BOARD=virt`
installs the four from a signed local mirror, then checks Dropbear with no sftp-server, key
generation and fingerprints, `ssh` to the board's own Dropbear with `known_hosts`, the agent,
`ssh-keyscan`, the Mac's `scp` (SFTP and `-O`) and `sftp` both ways, rsync over ssh, `ssh-copy-id`
on the board and the Mac's `ssh-copy-id -s`, autossh restarting ssh, and sshpass.

## System calls these ports needed

The kernel answers `clock_getres` and the coarse, raw, boot-time and CPU-time clocks; `mremap`
shrinks a mapping in place and says EFAULT for memory that is not mapped, so musl's
`pthread_getattr_np` finds the main thread's stack; `madvise(MADV_DONTNEED)` hands back zeroed
pages; `getrlimit(RLIMIT_NOFILE)` says 64, the real limit; `posix_fadvise` is accepted; and
`eventfd` and `epoll` (level and edge triggered, one-shot, blocking with a timeout and woken by
other threads) are there. `make test-calls BOARD=virt` checks each of them from a C program.

## Chromium

A basic headless Chromium (`build/args/headless.gn` plus `use_xkbcommon=false`, the NSS options
off, `use_partition_alloc_as_malloc=false`) bundles nearly every library it uses. Beyond musl it
links `libatomic` and an empty `libresolv`, which `make devtools` already has, and `libuuid` for
its own fontconfig, now a package. What it needs that Bramble lacks is in the kernel: a process
has a 1 GB address space in which every mapping is backed by zeroed memory at once, up to 256 MB,
while PartitionAlloc and V8 reserve many gigabytes up front; files cannot be mapped, and shared
memory (`memfd_create`, `MAP_SHARED`) does not exist; `/proc/self/exe` cannot be read; and a
process may hold 64 descriptors and 64 threads. Upstream Chromium has no musl target either, so
the build would take Alpine's musl patches and a Linux x86-64 build machine.

## Node.js

`make node` builds Node.js 26.15.0 with npm in the pinned Alpine container, with Bramble's own gcc
(like `make llvm`; it needs Docker and `make devtools`), as one static PIE with small ICU, and packs
it as `build/node/pkg/node.pkg`.

| package | version | licence | installs |
|---|---|---|---|
| `node` | 26.15.0 | MIT (bundled parts listed in its `LICENSE`); npm Artistic-2.0 | `/usr/bin/node`, `/usr/bin/npm`, `/usr/bin/npx`, `/usr/lib/node_modules/npm` |

`/usr/bin/node` is packed as a `.app` with the `home`, `drives`, `network`, `shell` and `jit`
permissions and also carries Bramble's JIT note (`jitnote.S`), so V8 may map write+execute memory
and runs with its JIT; see `docs/webkit-kernel.md`. `npm` and `npx` are two-line `#!/usr/bin/node`
scripts that load npm from `/usr/lib/node_modules/npm`. The Linux headers the build includes are
small stand-ins in `include/`, written for this port. `make test-node BOARD=virt` (or `BOARD=pi3`)
runs `user/linux/nodetest/run.js` under QEMU, npm scripts and a registry install included. The
package is 99 MiB, more than the 64 MiB of memory storage a cardless Bramble has, so it needs a
card.

## Servers

`make servers` builds Erlang/OTP, Elixir and PostgreSQL as packages of files in
`build/servers/pkg`, against the static `openssl` and `zlib` from `make libs`.

| package | version | licence | installs | depends on |
|---|---|---|---|---|
| `erlang` | OTP 28.5.0.10 (ERTS 16.4.0.9) | Apache-2.0 | `erl`, `erlc`, `escript`, `/usr/lib/erlang` | |
| `elixir` | 1.20.5 | Apache-2.0 | `elixir`, `elixirc`, `iex`, `mix`, `/usr/lib/elixir` | erlang |
| `postgresql-client` | 18.7 | PostgreSQL | `psql`, `pg_dump`, `libpq.a` with headers and `libpq.pc` | |
| `postgresql` | 18.7 | PostgreSQL | `postgres`, `initdb`, `pg_ctl`, `/usr/share/postgresql` | postgresql-client |

Erlang is built twice from the same source: once for the Mac, to compile Elixir and the bytecode,
and once for Bramble without the JIT, with every NIF and driver linked in statically, crypto against
the static OpenSSL, and ncurses for the terminal. wx, odbc, observer, debugger, et, megaco,
jinterface, diameter, snmp, eldap, ftp, tftp, mnesia, reltool, common_test, dialyzer, edoc, os_mon,
xmerl and ssh are left out, and the bytecode is stripped of everything but its attributes. Elixir is
compiled on the Mac with that Erlang; protocols keep their debug info so Mix can consolidate them.
`erl` is a small launcher that sets what the `erl` script would and runs `erlexec`; `elixir`,
`elixirc`, `iex` and `mix` are one launcher that builds the `erl` command line as Elixir's scripts
do.

PostgreSQL is configured without ICU, readline, LLVM, Perl, Python or Tcl. Bramble cannot load
shared objects, so `bramble.patch` and `builtin.c` link PL/pgSQL and the Snowball stemmers into
`postgres` and let the module loader find them in a table; other extensions cannot be loaded. The
patch also makes `pg_ctl` start the server without `exec` in a shell, and lets single-user mode
(as in `initdb`) run on private memory. The server uses POSIX shared memory for its dynamic
segments, its self-pipe for latches, and no `preadv`/`pwritev`.

`make test-servers BOARD=virt` serves the packages from a throwaway signed repository and checks,
in three boots: `erl -eval`, an escript using `crypto:hash/2`, `ssl` and `gen_tcp` both ways with
the host, `erlc`; `elixir -e`, `elixirc`, `mix new`, `mix compile`, `mix test` and `iex`; `psql` and
`pg_dump` over TLS to a throwaway PostgreSQL on the host (set `HOST_PG_BIN` to its `bin` folder).
The server does not fit beside its data in the 64 MiB of memory storage a cardless Bramble has, so
`make test-servers-sd BOARD=pi3` runs it on a card image: install, `initdb` and `postgres --single`,
then the multi-user server with four concurrent clients, `psql` and `pg_dump` on the Unix socket and
`psql` from the host over TCP.

What does not work yet:

- A server cannot outlive the command that started it: when a command line ends, the shell ends
  every process in its group, so `pg_ctl start` returns and the postmaster is gone. Run
  `postgres -D data` in the foreground of one terminal and connect from another.
- TCP to `127.0.0.1` never connects, so local clients use the Unix socket. Mix uses loopback TCP to
  coordinate builds; the port gives its pub/sub connect a 2-second limit, and the `mix` launcher
  sets `MIX_OS_CONCURRENCY_LOCK=0` unless it is already set.
- `os:cmd/1` and ports opened with `{spawn, ...}` go through `/bin/sh -c "exec ..."`, and the shell
  has no `exec`; `open_port({spawn_executable, ...})` works.
- `mix new NAME` needs an absolute path: changing into a relative directory fails.
- An Erlang timer of about 25 seconds or more sometimes never fires: `timer:sleep(41000)` hung in 9
  of 13 runs, also with `ERL_FLAGS="+S 1"`. Shorter timers have always fired, and C programs that
  wait 41 seconds in `epoll_wait`, `futex`, `timerfd`, `ppoll`, `nanosleep` or a condition variable
  wake on time.


## Debian (glibc)

`sdk/debian` is not a port: its lists name Debian 13 binary packages that `scripts/debroot.py` unpacks
unchanged into `/usr/compat/debian`, for the `debian-base` and `debian-gtk` packages (see
[docs/glibc.md](../../docs/glibc.md)). glibc is LGPL-2.1-or-later, bash, coreutils, git and most of the
rest GPL-2 or GPL-3, GTK 3 LGPL-2.1-or-later; each Debian package's `copyright` file travels in
`usr/share/doc/PACKAGE/`. Every binary and source package with its version is listed in
`usr/share/doc/bramble-compat/` in the tree and in each package, and `make debian-sources` fetches
the matching Debian source packages into `build/debian/sources` for `pool/src`.
