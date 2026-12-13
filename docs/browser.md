# Browser

Bramble has a web browser: [Cog](https://github.com/Igalia/cog) 0.18.5, a small browser shell, on [WPE WebKit](https://wpewebkit.org) 2.54.4, the WebKit port for embedded Linux. It is a Wayland client of `wayland.app` (see [wayland.md](wayland.md)) and comes from the package repository, not the base system: `pkg install browser` or `pkg install cog`, or Install on "browser" or "Browser" in Packages. It then shows in the Launchpad as Browser, with a globe icon.

## Using it

The Browser opens on an empty page with an address bar at the top. Type an address and press Return; a word without a dot or a scheme is searched for. Keys:

| Key | Does |
|---|---|
| ⌘L | show the address bar with the current address selected; Esc hides it |
| ⌘[ or Alt+← | back |
| ⌘] or Alt+→ | forward |
| ⌘R | reload |
| ⌘W or the red button | close the window and quit |

⌘Q is kept by the desktop and quits the Wayland bridge, which closes every Wayland window, not only the Browser's; use ⌘W. The function keys, F5 included, never reach the Browser.

`cog URL` from the Terminal opens a page straight away. The window title follows the page title.

## Packages

| Package | Holds | Size |
|---|---|---|
| `webkit-libs` | the shared libraries WPE WebKit needs (list below), the GIO OpenSSL module, fontconfig's configuration, the Mozilla CA list (`/usr/lib/ssl/cert.pem`), a small xkb keymap and MIME table | 49 MB |
| `icu` | ICU 79.1 (`libicudata`, `libicuuc`, `libicui18n`) | 38 MB |
| `wpewebkit` | `libWPEWebKit-2.0.so.1` (with WPE Platform built in), the injected bundle, `WPEWebProcess` and `WPENetworkProcess` | 58 MB |
| `web-fonts` | fonts for pages, in `/usr/share/fonts`: DejaVu Sans, Serif and Sans Mono; Liberation Sans, Serif and Mono (the same widths as Arial, Times New Roman and Courier New, which fontconfig maps to them); Noto Sans, Serif and Sans Mono; Noto Color Emoji | 26 MB |
| `cog-libs` | `libcogcore` in `/usr/lib/cog` and Cog's licence | 68 KB |
| `cog` | `cog.app`, the Browser; it needs the five above | 80 KB |
| `browser` | a note; it depends on the six above | under 1 KB |

`cog.app` finds `libcogcore` through its run path (`DT_RPATH /usr/lib/cog`, linked with `-Wl,-rpath,/usr/lib/cog`). An app's manifest cannot carry `depends` (a kernel before 0.28 refuses a manifest key it does not know), so an app's needs come from the signed package details beside the index: the fourth column of `sdk/package-info.txt` (`cog … cog-libs,wpewebkit,webkit-libs,icu,web-fonts`) becomes the `needs` field of `meta`, and `pkg install cog` installs them first, as it does a files package's `depends`. `pkg` keeps an installed app's needs in `/Packages/NAME.list`. Starting an app whose needs are not all installed stops with one line, for example `cog.app needs web-fonts, which is not installed; run pkg install cog to add it`, before the dynamic loader runs: Bramble's shell prints it, and a program that runs the app (zsh, for one) gets it on its standard error before `exec` fails with "permission denied". `pkg install` of an installed app adds whatever it lacks.

Up to 0.18.5, `libcogcore` was `/usr/lib/libcogcore.so.9` in `browser`, and `cog` needed nothing, so `pkg install cog` alone gave a Browser that could not start. The library moved to a new path rather than changing owner: pkg refuses a package whose files belong to another installed package, and with `browser` upgraded after `cog-libs` that move would fail. `pkg upgrade` from 0.18.5 (all three at 0.18.5.1):

- with this kernel: `cog` 0.18.5.1 brings `cog-libs`, then `browser` 0.18.5.1 takes `/usr/lib/libcogcore.so.9` away;
- with an older kernel, which ignores an app's needs: `browser` 0.18.5.1 depends on `cog-libs` itself, so `cog-libs` comes with it, and the old `/usr/lib/libcogcore.so.9` is removed only when `browser` is upgraded. Until then the new `cog` finds the old library through the usual search path. `pkg install cog` alone still gives an incomplete Browser on such a kernel; `pkg install browser` does not.

The libraries are shared (`.so`), unlike the static libraries in the `Library for builds` packages, and only their versioned names are shipped, so they never clash with those packages. Every package keeps its licences under `/usr/share/licenses`.

`make browser` builds everything, `make browserpkg` packs it into `build/repo-ports`, and `make test-browser` (BOARD=pi3 GPU=sim) tests it.

## Versions and how it is built

Every library has its own script in `sdk/ports/NAME/`, `build.sh` for the new ones and `shared.sh` for a shared build of a library Bramble already ports statically. They run in a pinned Alpine container (Docker through colima) with a GCC 16.2.0 and binutils 2.47 built by `sdk/ports/libstdcxx` against Bramble's musl 1.2.6 headers and libc, with `--enable-shared`, since Bramble's own GCC has only a static libstdc++. The scripts share `sdk/ports/browser.sh` (host side: download with SHA-256, stamp, run) and `sdk/ports/browser-inside.sh` (container side: meson, cmake and configure helpers, install into a sysroot). Each tarball is checked against its pinned SHA-256 and kept in `build/browser/dist`.

| Port | Version | Licence |
|---|---|---|
| libstdc++, libgcc_s (GCC) | 16.2.0 | GPL-3.0 with the GCC Runtime Library Exception |
| zlib | 1.4 | Zlib |
| libffi | 3.8.3 | MIT |
| PCRE2 | 10.49 | BSD-3-Clause |
| GLib (glib, gobject, gio, gmodule) | 2.90.2 | LGPL-2.1-or-later |
| expat | 2.11.0 | MIT |
| libpng | 1.6.59 | libpng-2.0 |
| libjpeg-turbo | 3.2.1 | IJG, BSD-3-Clause |
| libwebp | 1.6.0 | BSD-3-Clause |
| Brotli | 1.2.1 | MIT |
| FreeType (with Brotli, for WOFF2) | 2.15.0 | FTL |
| fontconfig | 2.18.4 | MIT-style |
| ICU | 79.1 | Unicode-3.0 |
| HarfBuzz (with FreeType and ICU) | 15.2.0 | MIT |
| libxml2 | 2.15.4 | MIT |
| SQLite | 3.55.0 | public domain |
| OpenSSL | 3.5.10 | Apache-2.0 |
| libwayland (client, egl) | 1.26.0 | MIT |
| wayland-protocols | 1.50 | MIT |
| libxkbcommon | 1.13.3 | MIT |
| libpsl (built-in list) | 0.23.3 | MIT |
| nghttp2 (library only) | 1.71.0 | MIT |
| libsoup | 3.8.1 | LGPL-2.0-or-later |
| glib-networking (OpenSSL backend) | 2.90.1 | LGPL-2.1-or-later |
| libgpg-error | 1.62 | LGPL-2.1-or-later |
| libgcrypt | 1.12.5 | LGPL-2.1-or-later |
| libtasn1 | 4.21.0 | LGPL-2.1-or-later |
| Mesa EGL and GLES 2 (Bramble's static build, linked into `libEGL.so.1`) | 26.3.1 | MIT |
| libwpe | 1.16.3 | BSD-2-Clause |
| libepoxy | 1.5.10 | MIT |
| WPE WebKit (with Skia, bundled) | 2.54.4 | LGPL-2.1, BSD-2-Clause, BSD-3-Clause (Skia) |
| Cog | 0.18.5 | MIT |
| DejaVu fonts | 2.37 | Bitstream Vera and public domain |
| Liberation fonts | 2.1.5 | OFL-1.1 |
| Noto Sans, Serif and Sans Mono (hinted TTF, notofonts.github.io at e454dbe) | 2.015 | OFL-1.1 |
| Noto Color Emoji (googlefonts/noto-emoji at 99701e0) | 2.057 | OFL-1.1 |

The LGPL and GPL source tarballs are kept exactly as downloaded in `build/browser/dist/SHA256/`: wpewebkit-2.54.4, glib-2.90.2, libsoup-3.8.1, glib-networking-2.90.1, libgcrypt-1.12.5, libgpg-error-1.62, libtasn1-4.21.0, gcc-16.2.0 and binutils-2.47. None of this is linked into the kernel: they are separate programs and libraries in packages.

### Switched off

WebKit is configured with CMake (`sdk/ports/wpewebkit/build.sh`). Off, and why:

| Switch | Why |
|---|---|
| `USE_GSTREAMER`, `ENABLE_VIDEO`, `ENABLE_WEB_AUDIO`, `ENABLE_MEDIA_STREAM`, `ENABLE_WEB_RTC`, `ENABLE_ENCRYPTED_MEDIA`, `ENABLE_WEB_CODECS`, `ENABLE_MEDIA_RECORDER`, `ENABLE_MEDIA_SESSION`, `ENABLE_SPEECH_SYNTHESIS` | no GStreamer port yet; `<video>` and `<audio>` show nothing |
| `ENABLE_BUBBLEWRAP_SANDBOX` | no bubblewrap or namespaces (seccomp is there, see [seccomp](seccomp.md)); Bramble's app permissions limit the processes instead |
| `USE_ATK` | no accessibility bus (`USE_ATSPI` is fixed on in WPE and stays idle without D-Bus) |
| `ENABLE_GAMEPAD` | no libmanette or evdev |
| `ENABLE_JOURNALD_LOG` | no journald; logs go to stderr |
| `ENABLE_INTROSPECTION`, `ENABLE_DOCUMENTATION` | not needed on the device |
| `ENABLE_WEBDRIVER`, `ENABLE_WEBDRIVER_BIDI`, `ENABLE_REMOTE_INSPECTOR` | no automation or remote inspector |
| `ENABLE_WEBGL`, `ENABLE_WEBXR`, `USE_GBM`, `USE_LIBDRM`, `ENABLE_GPU_PROCESS`, `USE_VULKAN` | no DMA-BUF or GBM, and pages draw on the CPU (below) |
| `ENABLE_WPE_PLATFORM_DRM`, `ENABLE_WPE_QT_API` | only the Wayland and headless platforms are built |
| `USE_AVIF`, `USE_JPEGXL`, `USE_LCMS`, `USE_LIBHYPHEN`, `USE_LIBBACKTRACE`, `USE_SYSPROF_CAPTURE`, `USE_FLITE`, `ENABLE_SPELLCHECK`, `ENABLE_PDFJS`, `ENABLE_XSLT` | libraries not ported; AVIF and JPEG XL images do not show, PDFs are not shown inline |
| `USE_WOFF2` | FreeType reads WOFF2 itself through Brotli |
| `ENABLE_MEMORY_SAMPLER`, `ENABLE_RESOURCE_USAGE` | not needed |
| `ENABLE_MINIBROWSER`, `ENABLE_API_TESTS`, `ENABLE_LAYOUT_TESTS`, `ENABLE_COG` | Cog is built on its own |
| bmalloc and libpas (`USE_SYSTEM_MALLOC=ON`) | musl's malloc instead, so no Gigacage reservations of many gigabytes |

Four small patches: `compositing.patch` lets `WEBKIT_DISABLE_COMPOSITING_MODE` switch accelerated compositing off in WPE as it does in WebKitGTK, and `linux-headers.patch` makes the few `<linux/…>` and `<asm/…>` includes optional (the button codes from `linux/input.h` are defined in place and `memfd_create` comes from musl), since Linux's headers are not used here, and `no-libdrm.patch` defines the one DRM format code the UI process still uses when libdrm is off, and `jit-note.patch` marks the web process for the JIT (below).

Cog is built with no platform modules (`-Dplatforms=`): it uses WPE WebKit's own WPE Platform API. It is linked with `-Wl,-rpath,/usr/lib/cog`, where `cog-libs` puts `libcogcore`. `sdk/ports/cog/bramble.patch` adds `launcher/cog-bramble.c`: the address bar, the keys above, the window title and quitting when the window closes. The bridge sends ⌘ as `Mod4` (Super), which WPE does not turn into one of its modifiers (it looks only for a modifier named `Meta`), so Cog reads `Mod4` from the xkb state itself.

## Display path

The simplest path that works with the bridge, and the one chosen: **WPE Platform's Wayland backend in the UI process, and CPU drawing with Skia into shared memory in the web process.**

- The UI process (`cog`) uses `WPEDisplayWayland`: an `xdg_toplevel` with server-side decorations, `wl_seat` for keys and the pointer, and `wl_shm` buffers. These are exactly what `wayland.app` offers, so nothing had to be added to the bridge.
- The web process draws each frame with Skia on the CPU (`NonCompositedFrameRenderer`) into a shared-memory buffer that the UI process attaches to its `wl_surface` as a `wl_shm` buffer. The bridge copies the damaged part into the Bramble window.
- Accelerated compositing is off (`WEBKIT_DISABLE_COMPOSITING_MODE=1`, set by Cog). With it on, WPE wants DMA-BUF buffers rendered by GL (`zwp_linux_dmabuf_v1`), which neither the bridge nor Bramble's Mesa has, and the GPU path would add a GPU process.
- The web process still asks EGL for a surfaceless display when it starts (`PlatformDisplaySurfaceless`), so Mesa's EGL is shipped as a shared `libEGL.so.1` that libepoxy loads; it is not used to draw.
- Cog asks for the Wayland display by name (`WPE_DISPLAY=wpe-display-wayland`), so there is no fallback: if it cannot reach the bridge, WPE WebKit stops it with `Failed to connect to display of type wayland: Failed to connect to default Wayland display` and no window opens. libwayland finds the socket through `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY`, which the kernel gives every program in a login session, zsh in the Terminal and what it starts included (see [wayland.md](wayland.md)).

The other paths were not taken: the legacy `libwpe` backend API would need `wpebackend-fdo`, which only hands over EGL images; the WPE DRM platform would need KMS and a GBM device; the headless platform draws nothing on screen.

Display scale: WPE WebKit 2.54's Wayland backend takes its scale only from `wl_output.scale`, a whole number, so at a desktop scale of 1.25 (1080 lines) it drew pages at 1 and the bridge stretched them by 1.25 with nearest scaling. Cog's Bramble patch binds `wp_fractional_scale_v1` and `wp_viewporter` itself: it gives the view the preferred scale with `wpe_toplevel_scale_changed` (again whenever WPE puts back the output's whole number), sets the buffer scale to 1, and sets the viewport's destination to the view's size whenever it changes. WebKit then draws into a buffer the window's size in pixels, which the bridge copies unscaled. WebKit rounds the buffer size down and WPE drops buffers that do not match a maximised window, so at a fractional scale the bridge sizes such a client only in steps that come to whole pixels (4 at 1.25, 2 at 1.5).

## JavaScript JIT

WebKit is built with the JIT (`ENABLE_JIT=ON`). At start-up JavaScriptCore reserves 512 MB of memory that is readable, writable and executable at once for its machine code. Bramble refuses a mapping that is both writable and executable (`mmap` and `mprotect` answer `EACCES`) unless the program asks for one: an app with the `jit` permission, or a program carrying Bramble's JIT note (an ELF note named `Bramble`, type 1, in section `.note.bramble.jit`). `jit-note.patch` puts the note into `WPEWebProcess` only, so pages' JavaScript may be compiled while Cog and the network process keep W^X.

A kernel that does not know the note refuses the reservation as well. JavaScriptCore takes that as "no JIT" and runs JavaScript in its interpreter (LLInt), and so do WebAssembly and regular expressions; pages work, only more slowly. Tried under QEMU on a kernel with the note and the `jit` permission: the web process got its pool (`Got executable pool reservation at 0x40075c2000...0x40275c2000`), Cog and the network process got none (address 0), and the test page drew and computed the same values. How much faster pages are with the JIT has not been measured.

`env JSC_verboseExecutablePoolAllocation=1 cog URL` in the Terminal shows which: the web process prints `Got executable pool reservation at 0x…`, with an address of 0 when the JIT is off.

## Memory

Measured by `make test-browser` under QEMU (raspi3b, 960 MB of memory) with `ps aux` and `free -m`, after the test has opened the `file://` page, the `http://` page and gone back. WebKit starts a new web process when a page moves to another site and keeps the previous ones suspended for back and forward, so three web processes are running. RSS in MB:

| Process | Kernel copying whole files | Kernel paging files from a shared cache |
|---|---|---|
| `cog` (UI process) | 149 | 35 |
| `WPENetworkProcess` | 123 | 25 |
| `WPEWebProcess`, three of them | 162, 162, 146 | 61, 59, 37 |
| `wayland.app` | 9 | 8 |
| Used in all (`free -m`), before → with the Browser | 47 → 801 | 47 → 185 |

A kernel that copies every library a process maps into that process whole gives each WebKit process its own copy of `libWPEWebKit` (58 MB), ICU (38 MB) and the rest, and a Pi 3B has about 160 MB left with three pages visited. With file maps paged in on demand from a shared page cache, the same run leaves 774 MB free and the JIT is on; it also opens the Browser in 17 s instead of 101 s under QEMU. `cog --doc-viewer URL` uses WebKit's document-viewer cache model, which keeps no pages for back and forward (not measured).

## On a real Pi

1. A card made with `make sdcard` has it already: its six packages are in `bramble-packages.cpio` and go in at the first start, and every later start mounts their files from that file on the card instead of reading them into memory (see [card-packages.md](card-packages.md)); on a read-only card they take about 171 MiB of memory (`pkg remove browser cog wpewebkit webkit-libs icu web-fonts` frees it). Otherwise install it from the repository: in Packages search for "browser" and press Install, or in the Terminal `pkg install browser`. The download is about 180 MB. Installed, the files take about 175 MB and the package images, which `pkg` keeps in `/Packages`, about 180 MB more, so about 360 MB in all. A Pi started from its SD card keeps them on the card; without a card (QEMU with only an initrd) they do not fit in the RAM file system, which holds a quarter of free memory, about 234 MB on a Pi 3B, so the test gives QEMU a card image.
2. Open Browser from the Launchpad. The Launchpad starts programs without the `window` permission through a Terminal window (as for every Wayland client), so a Terminal opens beside the Browser; it shows WebKit's messages and can be closed after the Browser.
3. For web pages the Pi needs a network connection (Ethernet or Wi-Fi) and the right date and time, or HTTPS certificates are refused.

A Pi 3B with 1 GB of memory runs one tab; see Memory above. A Pi 4 or Pi 5 has room to spare.

## Speed

Measured with `make test-browser-speed` (BOARD=pi3 GPU=sim) under QEMU's raspi3b on a busy Mac, so figures move by 10–20% from run to run; the ratios matter more than the milliseconds. The test serves five pages from the host: `start` (blank), `text` (87,500 characters of prose), `layout` (360 flex and grid cards, laid out six times at two widths), `js` (a sieve, object churn, string building and regular expressions; it must compute 11301) and `scroll` (90 `scrollBy` frames). Each page reports its own `performance.now()` figures to the host through a beacon, and the test reads `/proc/bramble/speed` (below) between pages for system calls, time on core 0, waits for core 0, wake-ups, copies and file reads per process and thread. It fails if the window takes over 45 s, the scroll median is over 60 ms, scrolling makes over 1,200 system calls or 300 pointless retries a frame, the JavaScript result is wrong, a frame is copied through the kernel, or the JIT is not on.

| | Before | After |
|---|---|---|
| Window open, from Return | about 16 s (21.0 s less 4.6 s of typing) | 12.6 s |
| `start` page drawn (in-page time) | 4.5 s | 3.7 s |
| `text` | 1.77 s | 1.82 s |
| `layout` (page done; relayout ×6 / repaint) | 9.0 s (932 ms / 5.96 s) | 7.4 s (621 ms / 4.28 s) |
| `js` total (sieve, objects, strings, regex) | 4327 ms (373, 2268, 501, 118) | 3005 ms (238, 685, 598, 141) |
| `scroll`: median / p95 frame, 90 frames | 120 / 195 ms, 11.0 s | 26 / 35 ms, 2.5 s |
| System calls while scrolling | 187,887 (ppoll 154,450, 4.5 s on core 0) | 34,362 (ppoll 10,214, 0.12 s) |
| Retried calls that blocked again while scrolling | 148,287 | 5,780 |
| Kernel copies while scrolling | 91 presents, 208 MB on core 0 | none; 95 swaps of the shared surface (the bridge's copy, 2.2 MB a frame, on cores 1–3) |
| Core 0 busy while scrolling | 8.9 s of 12.7 s | 2.8 s of 3.2 s |
| Memory used (`free -m`); RSS of cog / network / web process | 164 MB; 35 / 26 / 82 MB | 166 MB; 35 / 26 / 82 MB |

Step by step (the JIT run; each row adds to the one above):

| Change | Window* | `layout` | `js` | Scroll median / p95 | Scroll system calls |
|---|---|---|---|---|---|
| Before | 21.0 s | 9.0 s | 4327 ms | 120 / 195 ms | 187,887 |
| A blocked call retried in place, waking at its own deadline | 20.0 s | 9.3 s | 2812 ms | 61 / 123 ms | 169,623 |
| Keyed wake-ups for pipes, socket pairs, packets and eventfds | 18.9 s | 5.6 s | 6384 ms† | 73 ms | 67,284 |
| Window apps and Linux programs no longer hold each other's cores; the bridge draws into shared surfaces | 18.5 s | 7.1 s | 2178 ms | 27 / 36 ms | 60,187 |
| Program threads start on a free core 1–3 instead of core 0 | 11.8 s* | 7.8 s | 2658 ms | 22 / 37 ms | 54,645 |
| Every waitable descriptor keyed; timerfds wake at their own time | 12.0 s* | 11.8 s‡ | 3002 ms | 27 / 37 ms | 33,732 |

\* The first four rows count from the first typed key, the last two from Return; typing takes about 4.6 s. † Core 0 starved the web process while a window app's loop held it (fixed in the next row). ‡ A noisy run; the final run above gives 7.4 s. Reading 16 file pages at a time on a fault was tried and taken out: under QEMU the SD card reads about 6 MB/s whatever the size, so it read twice the bytes and the launch spent 15 s instead of 8 s reading files.

What the time went on, largest first:

1. **Wake-up storms.** Every pipe write, socket send or eventfd change used to wake every thread blocked in `ppoll`, `epoll_pwait`, `read` or `futex` in every process, and each woken thread ran its call again on core 0 to find nothing: 148,287 of the 154,450 `ppoll` calls while scrolling, 4.5 s of core 0. A woken call also went back out to user space before trying again. Now the kernel retries a blocked call without leaving it, a call that waits on descriptors records which ones (`files::Stirs`), and a wake names what changed (`files::stir(key)`, the last 256 kept), so only threads waiting on that pipe, socket or eventfd run again. Descriptors without a key of their own (network sockets, terminals, timers) still wake on network and notify events, on any wake that names nothing, and at their deadline.
2. **Launch is file reads.** Opening the Browser pages in about 10,000 pages (40 MB) of `libWPEWebKit`, ICU and the rest from the card, one 4 KB read at a time on core 0: 8.3 s of the 12.6 s. Pages are shared between processes, but a second launch reads them all again, because a file's pages are dropped when its last process exits. Keeping recently used file pages while memory is free would save most of that on every launch after the first; not done here.
3. **Core 0 running user code.** A thread that had been running on core 0 stayed there, so the web process ran 0.9 s of its 1.4 s of scrolling on core 0, which also answers every system call. Threads now go to a free core first: over the whole run the web process's main thread ran 11.5 s on cores 1–3 and 0.45 s on core 0, and its JIT threads 0.39 s and 0.03 s.
4. **Copies.** Each frame was copied from the bridge into the kernel (`win_present`, 2.3 MB, 3.6 ms of core 0 a frame). The bridge now uses shared surfaces (`win_surface`/`win_swap`): it copies the damaged part into the back buffer on its own core and the kernel swaps two pointers. The swap returns once the desktop has taken the frame, so the bridge never draws into a buffer the desktop may still read (see [desktop-out-of-kernel.md](desktop-out-of-kernel.md)). Per frame that leaves the web process drawing into its shared-memory buffer (WebKit), the bridge's copy of the damage, and composition, which is a hardware plane on a Pi (see [gl.md](gl.md)) but a CPU copy in the simulated GPU: `ws_display` takes 3–7 ms of core 0 a frame under GPU=sim, 0.47 s of the 2.8 s that core 0 is busy while scrolling. That cost is only in the simulator.
5. **`mmap`/`munmap` churn.** WebKit is built with musl's malloc (`USE_SYSTEM_MALLOC=ON`), which maps and unmaps large blocks in bursts: about 8,000 of each during `layout`, with `munmap` at 70 µs (0.56 s). bmalloc would avoid it, but it reserves gigabytes of address space (above); not changed.

`clock_gettime` (about 20,000 calls a run, 3.7 µs each) has no vDSO and is a real call; it costs 70 ms a run and was left alone. Why core 0 matters and what could move off it: [core0.md](core0.md).

### JIT on and off

The JIT is on in the web process: with `JSC_verboseExecutablePoolAllocation=1` it reports its pool at `0x40075c2000`, and the test checks that it does (and that `JSC_useJIT=false` reports none). The JIT's compiler threads (`JITWorker`) and the garbage collector's helpers (`HeapHelper`) are ordinary threads and run on cores 1–3 like the rest.

| | JIT | No JIT |
|---|---|---|
| Window open | 12.6 s | 15.0 s |
| `layout` | 7.4 s | 8.2 s |
| `js` total (sieve, objects, strings, regex) | 3005 ms (238, 685, 598, 141) | 2460 ms (203, 476, 279, 308) |
| Scroll median / p95 | 26 / 35 ms | 23 / 30 ms |
| Web process RSS | 82 MB | 75 MB |

Under QEMU the JIT loses on plain JavaScript: QEMU translates the guest's code for the Mac, and machine code the guest writes and then runs has to be translated again each time; the first touch of a fresh JIT page also costs about 0.9 ms (721 faults, 0.63 s for the busiest JIT thread). Regular expressions, compiled once, are twice as fast with it. On a real Cortex-A53, A72 or A76 there is no translation, and WebKit's JIT is usually several times faster than its interpreter; not measured on hardware.

### Memory

After the five pages: cog 35 MB, the network process 26 MB, the web process 82 MB (75 MB without the JIT) and `wayland.app` 15 MB RSS; 166 MB used of 960 MB. Library pages are shared, so the RSS figures overlap. Merging the WebKit processes would need a WebKit change (WPE always starts a network process) and was not attempted.

### GPU on Pi 4 and 5

WebKit draws on the CPU here (Skia, compositing off). A GPU path would need Mesa's V3D driver drawing for WebKit (`zwp_linux_dmabuf_v1` buffers in the bridge and V3D buffer objects shared across processes), or a read-back of each frame with `glReadPixels`, which costs a copy as large as the one it saves. Bramble's V3D 4.2/7.1 driver and Mesa build exist but have never run on a Pi 4 or 5, and QEMU has no V3D, so nothing here could show it is faster; it stays off. The Pi's hardware planes already compose windows without a CPU copy.

### `/proc/bramble/speed`

Readable by anyone. All counts are since boot, except the per-thread rows, which start at the first read, so read it once before the run you measure:

- `seconds`; `calls N core0_us N` (system calls and core 0's time in them); `slices N wait_us N lag_us N` (user runs, their time waiting for core 0 and waiting to start on another core), with `wait_hist` and `lag_hist`;
- `cores 0:MS 1:MS …` (busy ms per core) and `idle0_ms`;
- `presents`/`present_bytes` and `swaps`/`swap_pixels` (window copies);
- `events N keyed K net N notify N` (wake-ups, and how many named one file);
- `file_pages N file_us N` (file pages read on faults, and the time);
- `call NR COUNT US` per system call, and `thread TID TGID LAYER NAME …` per thread: calls, time on cores 1–3 and on core 0, waits, blocked and retried calls, faults.

### On a Pi 5

None of the figures above come from hardware. To measure:

1. On a Mac or PC on the same network: `python3 scripts/browser-speed.py --serve 8080`. It prints each page's figures as they arrive.
2. On the Pi, with the Browser installed, in the Terminal: `cat /proc/bramble/speed > /root/a.txt`, then `cog http://MAC:8080/start.html?run=pi5`. The pages follow one another; when the last one says done, press ⌘W and run `cat /proc/bramble/speed > /root/b.txt`.
3. Again with `env JSC_useJIT=false cog http://MAC:8080/start.html?run=pi5-nojit`, and once with `env JSC_verboseExecutablePoolAllocation=1 cog http://MAC:8080/start.html` to see the JIT's pool address in the Terminal.
4. Copy `a.txt` and `b.txt` to the Mac (`scp` if SSH is on, or on the card) and run `python3 scripts/browser-speed.py --diff a.txt b.txt`: system calls, core 0 time, waits, copies, file reads and the busiest threads for the whole run.
5. `ps aux` and `free -m` with the last page open give memory.

## Tests

`make test-browser` (BOARD=pi3 GPU=sim):

1. Builds a signed test repository from `build/repo-ports` with a fresh key, serves it and a test page from a web server on the host (QEMU's user network reaches it as `10.0.2.2`), and makes a 2 GB FAT32 SD card image, since the packages do not fit in the RAM file system.
2. Boots the desktop under QEMU (raspi3b), logs in, waits for DHCP and the Wayland bridge, and publishes the 0.18.5 layout first (`cog` and `browser` 0.18.5 remade from the new packages with `libcogcore` back in `browser`, the package details without Cog's needs). `pkg install browser` must install it, with `df -h` before and after.
3. Publishes the new packages under a higher serial; `pkg upgrade` must leave every package at its new version, `/usr/lib/libcogcore.so.9` gone and `/usr/lib/cog/libcogcore.so.9` and Cog's licence in `cog-libs`.
4. Opens the Launchpad from the Dock and clicks Browser: Cog starts (through a Terminal) and gets a window from the bridge.
5. Clicks in the page, presses ⌘L and types `file:///System/Library/Documents/browser-test.html`, a page in the initrd. The screenshot must show two flex boxes side by side in the right colours with a 128×64 PNG below them, its two halves in order; the page's JavaScript reports through a beacon to the host (so through the network process) a sum of 30, the image's natural size, the flexible box's width (the window's width less 260) and `getComputedStyle`'s colour.
6. ⌘L again and the host's `http://10.0.2.2:PORT/web.html`: the same checks, and the host must have served the page and its image.
7. ⌘[ goes back to the `file://` page.
8. `ps aux` gives the memory figures, then ⌘W closes the window: Cog, the web process and the network process must end and the bridge keep running.
9. `pkg remove` takes every browser package away, and `pkg install cog` alone must bring `cog-libs`, `wpewebkit`, `webkit-libs`, `icu` and `web-fonts` and not `browser`; the Browser opens from the Launchpad and draws the `file://` page again.
10. `pkg remove cog web-fonts`, then `pkg install cog` from a repository whose details list no needs (as a kernel before 0.28 would install it), then the full details again: `/Packages/cog.app` must stop with `cog.app needs web-fonts, which is not installed; run pkg install cog to add it` and no loader errors, and `pkg install cog` must add `web-fonts`.

`make test-browser-display` (BOARD=pi3) puts zsh in the image, so the Terminal's shell is zsh as on a card with zsh installed, installs the browser, and opens it from the Launchpad, with `cog URL` typed in the Terminal, from the Launchpad again after `kill -9` of the Wayland bridge (the desktop starts it again), and in kiosk mode after a restart; each time the `file://` page must be drawn. Both tests fail if `Failed to connect to display of type` appears on the serial line or in an app's output.

`make test-browser-scale` (BOARD=pi3) boots a 1920×1080 desktop (scale 1.25), installs the browser and opens a page with 11 px text, a bar across the top and a canvas of one-device-pixel stripes. The page must report a `devicePixelRatio` of 1.25; the bridge's logged buffer must be the window's size in pixels; the stripes must be one pixel apart in the screenshot (a page drawn at 1 and stretched has pairs); and the bar must span the window. It then drags the window's right edge 200 px left: the buffer must match the new width, the page must report the new `innerWidth`, and the stripes and bar must hold.

`make test-browser-speed` (BOARD=pi3 GPU=sim) installs the browser the same way and runs the pages in "Speed" with the JIT and without; it fails on the limits listed there. `BRAMBLE_SPEED_RUNS=jit` runs one, and `BRAMBLE_SPEED_JSON=FILE` keeps every figure.

Before the package split, it passed on 10 Dec in about 8 minutes: the install takes about 160 s, the window opens about 100 s after the click, the `file://` page draws 6 s after Return and the `http://` page 63 s after (a new web process starts for the new site), and every check above holds. On a kernel that pages file maps from a shared cache and allows the JIT, it passes with the window after 17 s and the `http://` page after 10 s. `BRAMBLE_SHOTS=DIR` keeps the screenshots (Launchpad, empty Browser, both pages, back).

## Untested

- Real hardware: the Browser has run only under QEMU (raspi3b with the simulated GPU). Nothing here has been tried on a Pi 3, 4 or 5, including memory use on a 1 GB Pi 3B with real pages, USB keyboards and the speed of CPU drawing.
- HTTPS: the CA list and glib-networking's OpenSSL module are shipped, but the test loads only `file://` and `http://` pages; no HTTPS page has been opened.
- `BOARD=virt`: QEMU's virt machine has no display here, so the browser test does not run on it.
- Real web sites, scrolling by hand (the speed test scrolls from JavaScript), forms beyond the address bar, downloads, pop-up windows, and address bar typing with British, British Apple or Polish layouts.
- The JIT on hardware (under QEMU it is on and checked, but slower for plain JavaScript; see "Speed"); video, audio, WebRTC and WebGL, which are switched off.
- Every speed figure on a Pi; the steps are under "On a Pi 5" in "Speed".
- The missing-needs line when zsh (or another program) runs `/Packages/cog.app`: the test runs it from Bramble's shell, and its image has no zsh.
- `pkg upgrade` from 0.18.5, and `pkg install browser`, on a kernel before 0.28: the test runs this kernel only. Such a kernel ignores an app's needs, so `browser` 0.18.5.1 depends on `cog-libs` itself; that it then works is reasoned from the old `pkg` code, not run.
- Starting the Browser straight from the Launchpad without a Terminal, which needs the desktop to start programs that are not window apps (see "On a real Pi").
