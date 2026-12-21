# Moving the desktop out of the kernel

The desktop runs inside the kernel today. This plan moves it into user space in three stages, each useful on its own, so a desktop bug stops being a kernel crash. Priorities stay the same: reliability first, then speed.

## Why

- **Crashes stay contained.** `src/desktop` is about 19,100 of the kernel's 69,000 lines, all running at EL1. A bug in Files, the Dock or a menu stops SSH, Wi-Fi and file writes in progress. As a process, the desktop can crash and come back while everything else keeps running.
- **Untrusted files stop being parsed in the kernel.** Pictures from any card or USB drive, and icons inside downloaded `.app` packages, are decoded at EL1. A malformed file can crash or take over the system.
- **Smaller kernel.** The kernel keeps drivers, files, processes and memory, which matches the POSIX goal in `PLAN.md`.
- **Updates through `pkg`.** Desktop fixes can ship as packages instead of a new card.

## Today

- `src/main.rs` calls `desktop::run` from the kernel's main loop. The desktop owns the framebuffer, input, GPU planes and the terminal sessions.
- **Built-in parts:**
  - the compositor and window manager (`mod.rs`, `planes.rs`, `anim.rs`);
  - the menu bar, Dock, Launchpad, Spotlight and login screen;
  - Quick Look and the slideshow (`viewer.rs`, `slideshow.rs`);
  - Files (`files.rs`, `disks.rs`), Settings (`settings.rs`, `prefs.rs`), Activity Monitor (`monitor.rs`, `sysinfo.rs`) and Terminal (`term.rs`, backed by kernel shell sessions).
- **SDK apps** (Sketch, Preview, Notes and others) are already separate EL0 processes. They use syscalls 1025–1031 (`WIN_OPEN`, `WIN_PRESENT`, `WIN_EVENT`, `WIN_CLOSE`, `WIN_TITLE`, `CLIP_SET`, `CLIP_GET`, in `src/shell/proc.rs`).
  - `WIN_PRESENT` copies the whole window into the kernel on every frame (`Client::present`).
  - Apps cannot start threads: `src/shell/app.rs` returns `ENOSYS` for `clone`.
- **Picture decoding in the kernel** is in `src/gfx` (`png`, `jpeg`, `gif`, `bmp`, `inflate`, `image`). It is called from:
  - `picture::load`: thumbnails, Quick Look, the slideshow, the Files gallery, Get Info, wallpapers and the Settings wallpaper list;
  - `art::read_art`: app icons from `.app` manifests;
  - `files.rs` and `info.rs`, to read picture dimensions.

  `sdk/crates/bramble-gui` carries its own copy of the same decoders.
- **Multi-core compositing:** the compositor splits the screen into bands across cores with `smp::parallel` (`planes.rs`). Ordinary processes already support threads through `clone_member` in `src/shell/group.rs`.

## Stage 0: measure first

Before moving anything, record a baseline on the Pi 3B and the Pi 5, with GPU planes on and off:
- frame time while dragging a window, scrolling the Files gallery, opening Launchpad and magnifying the Dock;
- latency from a key press and from a mouse move to the screen;
- memory in use with the desktop idle and with five windows open.

A `desktop stats` shell command prints these, and `scripts/gui-test.py` saves them for every run, so each later stage can be compared. These numbers set the budget for every stage:
- no more than 10% slower frame times on the Pi 3B;
- no more than one extra frame of input latency.

**Done when:** the numbers are in this file for both boards.

## Stage 1: decoding out of the kernel

**Size:** a few days. **Benefit:** the largest safety win for the work.

- **A user-space decoder.** Add `decode`, a small program built from the `bramble-gui` decoders. It takes a file and a target size, then returns scaled pixels or an error through a shared buffer. Each request gets a time limit and a memory limit. A crash, hang or error gives a placeholder icon and one log line; it never stops the desktop.
- **The kernel side.** `picture::load` and `art::read_art` call the helper instead of `src/gfx`. Results are cached the way thumbnails are now, so the helper runs once per file, not once per frame.
- **One request in flight.** Requests queue behind each other. The desktop shows a placeholder and redraws when the result arrives, so a slow JPEG never blocks a frame.
- **What stays in the kernel.**
  - Reading picture dimensions moves to the helper too.
  - Built-in artwork compiled into the kernel (the Bin icons) stays in the kernel, as decoded pixel data rather than PNG.
  - The font renderer stays.
- **Remove the kernel decoders.** Remove `png`, `jpeg`, `gif`, `bmp`, `inflate` and `image` from `src/gfx` once nothing uses them. Then the decoders exist only in `bramble-gui`.

**Tests**
- `gui-apps-test.py` passes unchanged: gallery, Quick Look, slideshow, wallpaper, Launchpad icons.
- A new test opens a folder of damaged pictures and checks that the desktop stays up and logs each failure.
- A decoder fuzz run in QEMU feeds truncated and corrupted PNG, JPEG, GIF and BMP files to the helper.

**Done when:** no picture or package icon is parsed at EL1, and Stage 0's numbers hold.

## Stage 2: built-in apps become processes

**Size:** about 6,000 lines to move, one app at a time.

Each built-in app becomes an SDK app with its own window, keeping its look, its log lines and its shortcuts. First, the window protocol needs version 2:
- **Shared surfaces.** A window's pixels live in memory shared between the app and the desktop, created with `mmap`. `WIN_PRESENT` sends only the changed rectangles, with no full copy.
- **App menus.** An app publishes its menus to the menu bar, which today shows the same generic menus for every SDK app.
- **More events:** drag and drop between windows, "open this file" requests from Files and Launchpad, and focus changes.
- **Threads.** `clone` with `CLONE_THREAD` is allowed for `.app` bundles, so an app can keep its window responsive while it works.

**Order:** the least risky app moves first.
1. **Activity Monitor.** It only reads, and needs process, CPU, memory, fan and temperature figures. These come from `/proc` files, which help ported tools too.
2. **Terminal.** It opens a pty (`/dev/ptmx`, already used by Dropbear) and runs the shell on it, as SSH sessions do. The in-kernel `term.rs` and its console slots go away.
3. **Settings.** It needs Wi-Fi, network, accounts, display and power controls. Each becomes a narrow syscall or a `/dev/bramble/...` file that checks the caller is an administrator, as `ifconfig` already does.
4. **Files**, last because it's the largest (`files.rs`, `disks.rs`). Mount and eject become syscalls. Quick Look and the slideshow move with Files, so all picture work then happens in user space.

**Tests**
- `gui-test.py` and `gui-apps-test.py` pass after each move, with the same log lines.
- A new test kills each moved app mid-use and checks that the desktop and the other apps carry on.

**Done when:** `src/desktop` holds only the compositor, window manager, Dock, menu bar, Launchpad, Spotlight and login screen.

## Stage 3: a desktop server process

**Size:** the largest stage. Start it only if Stages 1 and 2 met the Stage 0 budget on the Pi 3B.

The rest of `src/desktop` moves into one user-space program, the desktop server, like macOS's WindowServer. The kernel keeps a small, checked interface.

**The kernel keeps**
- **The framebuffer and the display engine.** The server sends a list of planes, and the kernel checks that every plane points at memory the server owns before writing the display list (`gpu.rs`).
- **Input devices.** Key and mouse events arrive as an event stream that only the desktop server may open.
- **The cursor.** The kernel moves the cursor plane straight from mouse interrupts, so pointer latency doesn't depend on the server's scheduling.
- **Password checks.** The login screen asks the kernel to check a password and never sees the account file.
- **The text console**, as the fallback when the server is not running.

**The server owns**
- compositing, the window manager, animations, the Dock, menu bar, Launchpad, Spotlight and the login screen;
- all app surfaces, through the shared memory from Stage 2.

**Keeping it running**
- **Restarting.** The server becomes a launch daemon with `KeepAlive`, so `launchd` starts it and starts it again if it exits. After three failed starts within a minute, it stops trying and leaves the text console and SSH running.
- **Windows survive a restart.** Window surfaces belong to the apps, not the server, so a restarted server finds the existing windows and draws them again. Apps keep running and keep their state.
- **Speed.** The server's compositing threads must run on all cores to keep today's banded compositing. First check that the scheduler spreads one process's threads across cores, and fix the scheduler if it doesn't.

**Tests**
- Both GUI tests pass with the server as a process.
- `GPU=sim` still compares the plane output against the CPU compositor.
- A new test kills the server mid-drag and checks that it comes back within two seconds, with the same windows, while an SSH session stays connected.

**Done when:**
- the kernel has no `src/desktop`;
- a desktop crash costs a two-second blink, not a reboot;
- Stage 0's numbers hold on both boards.

## Risks

- **Speed on the Pi 3B.** Extra switches between the desktop and the kernel, plus scheduling, may cost frames. Shared surfaces, the kernel-driven cursor and the GPU planes are the answers, and Stage 0's numbers decide whether Stage 3 goes ahead.
- **Two copies of shared code.** Theme, fonts and drawing helpers are used by both the kernel and `bramble-gui` until Stage 3 ends. Keep one source and build it for both rather than copying files.
- **New kernel interfaces.** Every new syscall or `/dev` file is code that must check its caller. Keep each one narrow and add it to the self-test.
- **Test churn.** The GUI tests rely on exact log lines, so each moved part keeps its log text.

## Order of work

1. Stage 0 baseline.
2. Stage 1 decoder helper, then remove the kernel decoders.
3. Window protocol version 2 (shared surfaces, menus, events, threads).
4. Stage 2: Activity Monitor, Terminal, Settings, then Files.
5. Measure against Stage 0, then decide on Stage 3.
6. Stage 3 desktop server, kernel-driven cursor, restart support.

## Progress

### Stage 0

- `desktop stats` prints frame time, input-to-screen delay and picture decoding time over the last 512 of each, plus memory. `desktop stats reset` starts again. It works over SSH.
- Every logout writes the same report to the log as `stats:` lines, so `boot.log` on the card has it. `scripts/gui-test.py` saves it as `desktop-stats.txt` in `BRAMBLE_SHOTS`.
- First numbers, from the desktop test in QEMU (Pi 3B model, simulated display engine, 9 December). These are only for spotting regressions between runs, not real speeds:
  - frame time: median 9.5 ms, 95th 42.9 ms;
  - input to screen: median 19.2 ms, 95th 51.3 ms;
  - kernel heap 23.6 MB.
- Still to do: numbers from the Pi 3B and the Pi 5.

### Stage 1

- `system/decode` is the helper. It ships in the firmware bundle and is published at boot as `/System/Library/CoreServices/decode.app`.
- The kernel reads the file and hands only its bytes to the helper with call 1040 (`DEC_TAKE`). The helper answers with call 1041 (`DEC_GIVE`): pixels, a size, or an error. Only the helper may use these calls.
- **Sealing.** The helper runs with the `PERM_SEALED` permission, so every path is refused. It has no network or window access and runs as uid 65534 with a 192 MB memory limit.
- **Limits.** `src/winserver/decoder.rs` drives it, with an 8-second limit. After a crash or a timeout the helper is stopped and started again on the next request. The caller gets an error and shows its usual placeholder.
- **Callers.** Every picture path goes through it: thumbnails, the gallery, Quick Look, the slideshow, wallpapers, Get Info, picture sizes and app icons. The Bin icons are built in, pre-decoded by `scripts/icon-raw.py` into `assets/icons/*.bri`.
- **Kernel decoders removed.** `src/gfx` no longer has `png`, `jpeg`, `gif`, `bmp`, `inflate` or `image`. The resize code moved to `bramble-gui`.
- **Tests.**
  - `make test-decoders` runs the decoders against damaged copies of a PNG, two JPEGs, a GIF and a BMP. One run of a million copies, and one of 100,000 with overflow checks, all failed cleanly.
  - `gui-apps-test.py` writes pictures that crash and hang the helper and checks the desktop carries on.
- **Background loading.** Thumbnails and the gallery preview queue their requests. The desktop loop gives the helper about 6 ms per pass, so frames keep drawing while a picture decodes. The gallery shows "Loading…" until its picture arrives.
  - Quick Look opens at once with "Loading…" and fits its window to the picture when it arrives.
  - The slideshow keeps the current picture up until the next one is ready, and fetches the one after it ahead of time.
  - Wallpapers, Get Info and app icons still ask and wait, after letting any queued job finish. They are small or read once.
  - Finished pictures nobody has collected yet are kept up to 32 at a time and 48 MB in all, oldest dropped first.
  - When Files leaves a folder, its queued and uncollected pictures are dropped. A window still showing them asks again.
  - The apps test opens a folder whose picture hangs the helper, then checks the desktop answers a key press before the 8-second limit cuts the helper off.
- **Still to do:**
  - None: resizing spreads over every core again, through threads (see Window protocol version 2).

### Window protocol version 2

- **Changed rectangles.** `WIN_PRESENT` takes an optional sixth argument: a pointer to a rectangle (x, y, width, height as four `u32`). Apps that pass 0, including every app built before this change, still send the whole window.
- **No full copy.** The kernel no longer reads the app's pixels into a buffer of its own. It copies only the changed rows, straight from the app's pages into the window's picture, and the desktop redraws only that part of the window. Before, every present allocated a buffer the size of the window and copied it three times.
- **SDK.** `Window::present_rect(x, y, w, h)` sends part of the window. Sketch uses it while the pointer moves, sending only the area below its toolbar unless the toolbar changed.
- **Whether a window can be seen at all.** Event 12 (`EV_SHOWN`) arrives with `a` 1 when the window is on the screen as the desktop sees it and 0 when it is not, and only when that answer changes: once when the window is created, then once at each turn. `hidden()` is the desktop's own answer — minimised, on another tab of its window, concealed by Hide or Hide Others, or a window the shell has no use for — and occlusion by another window is *not* in it, because a window behind another one is still there and still worth drawing. The desktop keeps what it last told each process and compares against it, in `shown_sent`, exactly as it keeps `focus_sent` for event 9, so an app is never told the same thing twice and never misses a change; a process that got no answer for a window because it was never bound is asked no question. A window that goes away is forgotten, and its number is answered again if a new window takes it. Every window is answered for itself, because it is the app that has to know about its own window: a Hide that takes five windows off the screen is five messages, sent together, and the pass over that table costs nothing when the answer for each window is the one its app already has. Apps do not have to understand event 12: an unknown kind looks to them like a timeout with nothing in it, which is what every app built before it saw.
- **App menus.** Call 1033 (`WIN_MENUS`) sends the app's menus as text: a line per menu title, then a tab-led line per item with its label, shortcut, id and flags (`d` disabled, `c` checked); `-` is a separator. Up to 8 menus of 40 items. The menu bar shows them between the app menu and Window, in place of the generic File and Edit. A pick arrives as event 10 with the item's id.
  - In the SDK, `Window::set_menus` sends them only when they change. `MenuItem::key("Save", 's')` uses the shortcut letter as the id, and `Event::shortcut` turns a pick into that key press, so apps reuse their existing shortcut code.
  - TextEdit, Sketch, Notes and Preview have their own menus. The apps test picks File › New Tab in TextEdit from the menu bar.
- **Threads.** Desktop apps can start threads with `clone(CLONE_THREAD | CLONE_VM | CLONE_SIGHAND)`, so `pthread_create` and Rust's `std::thread` work. Forking is still refused.
  - Each thread has its own task, wait state and time slice, and they share one memory map. A process holds up to 64 threads.
  - Threads of one app run on different cores at once. Every system call is still handled on the desktop core, one at a time, so a futex wake can't be lost.
  - `exit` ends one thread, clears its tid word and wakes anyone joining it. `exit_group` ends the process, and a crash in any thread ends the process.
  - Futex supports wait, wake, requeue and compare-requeue, with timeouts. `sched_getaffinity` reports the runner cores, so `available_parallelism` sees them.
  - Dropping a process first waits for every core to hand back its threads, so no core is left running a freed task.
  - The picture decoder resizes in bands of at least 32 rows, one per core, and the desktop spreads its threads over the free cores. The apps test checks the decoder started a second thread.
- **A present wakes the desktop.** A present that sends only a changed rectangle now asks for a frame by itself. Before, it showed only at the next input or timer, so a window could look stale until the pointer moved.
- **Drag and drop.** An app that calls `WIN_ACCEPT` (1035) takes files dropped on its window: the paths join its "open this file" queue and event 11 arrives with the drop point and the number of files. `WIN_DRAG` (1034) starts dragging files out of the app; the desktop draws the drag, and a drop lands where a drag from Files would: a Files window, the Desktop, the Bin or another app. Paths must be absolute and readable by the app.
  - In the SDK: `Window::accept_drops`, `Window::drag_files` and `Event::Drop`.
  - TextEdit, Preview and Sketch take drops. Preview drags pictures out of its sidebar.
  - The apps test drops a Desktop picture on Preview, then drags another from Preview's sidebar to the Bin.
- **Shared surfaces.** A window can have a shared surface: two buffers of pixels in memory that the app and the desktop both see. The app draws into one, hands it over, and draws the next frame into the other. Presenting copies nothing. When the desktop draws its next frame it reads the changed part straight from the shared pages into the window's picture (the one with the frame and rounded corners that the display engine shows); before, the present call copied it into a picture of its own first.
  - Call 1047 (`WIN_SURFACE`) takes the window, width, height and row stride in pixels, and maps the two buffers into the app, returning their address. Each buffer is `stride * height * 4` bytes rounded up to whole pages, the second straight after the first, in BGRA like the present call.
  - Call 1048 (`WIN_SWAP`) takes the window, the buffer index (0 or 1), the size of the picture in it and an optional changed rectangle, as the present call does. It returns the index of the buffer to draw into next, but only once the desktop has taken the swap message (or after 100 ms if it doesn't). The desktop takes messages at the start of a frame, after it has finished reading the old buffer, and from then on shows the handed-over buffer and never reads the other one, so a half-drawn frame can't reach the screen. Before this wait, that held only while the desktop happened to take the message within the app's next frame.
  - Only the changed rectangle is redrawn, as with present. The app's next buffer is one frame behind, so it must bring the rectangles it drew into the other buffer since across too. The SDK does this.
  - The picture may be smaller than the surface. After a resize the app asks for a new surface at the new size and unmaps the old one; the desktop keeps showing the old one until the first swap from the new one. The old pages stay alive, and stay correct on screen, until the desktop lets go of them.
  - The old present call still works, and an app can mix the two: a present switches the window back to copying until its next swap. Mesa's EGL falls back to it on kernels without shared surfaces.
- **Safety.** The memory is a shared object owned by the kernel (`task::Object`), the same kind `mmap` uses for shared memory, so the desktop reads kernel pages and never touches the app's address space or takes a fault: pages the app has unmapped are still there, and a page that was never written reads as zero.
  - Sizes are checked before anything is allocated: 1 to 8192 pixels a side, stride at least the width, the whole surface within the app's memory limit (otherwise `ENOMEM`). Every page is allocated when the surface is made, so drawing into it can't fail later.
  - A swap is refused (`EINVAL`) for another app's window, an index other than 0 or 1, a picture bigger than the surface or before any surface; a bad rectangle pointer gives `EFAULT`. Rectangles are clipped to the picture.
  - A window holds at most two surfaces (the one shown and the newest), so an app can't make the desktop keep more. They are freed when the window closes or the app ends, however it ends. The app's own mapping goes with its address space.
  - An app can scribble on a buffer the desktop is showing. That only spoils its own window, as with any picture it sends.
- **SDK.** `Window::present` and `Window::present_rect` use a shared surface by themselves, so every SDK app gets it with no change. The window keeps its own `screen` as before, and a present copies the changed rectangles, plus whatever the next buffer missed, from `screen` into the back buffer, then swaps. On a kernel without the calls it goes back to present. `Window::set_shared(false)` turns it off and `Window::shared` says whether it is in use.
  - C apps have `bw_surface_open`, `bw_surface_pixels`, `bw_surface_present` and `bw_surface_close` in `bramble.h`.
  - Mesa's EGL draws straight into the shared buffers: softpipe's colour buffer is the back buffer and `eglSwapBuffers` swaps it, so a GL frame is never copied. `bramble_shm_back` and `bramble_shm_present` in `egl_bramble.c` are the hook for a GPU driver (see `docs/gl.md`).
- **Measured.** QEMU raspi3b, `GPU=sim`, on a busy Mac, so these are for comparing runs, not real speeds. `make test-surf` runs the same app redrawing a 480x360 window as fast as it can, first copying, then shared, while the pointer moves:

  | | copied | shared |
  |---|---|---|
  | app frames per second | 619 | 1421 |
  | desktop time per present: median, 95th | 994 µs, 1041 µs | 1 µs, 4 µs |
  | frame time: median, 95th | 3.9 ms, 4.1 ms | 4.2 ms, 4.8 ms |
  | input to screen: median, 95th | 16.0 ms, 21.2 ms | 11.1 ms, 21.1 ms |

  The desktop now spends almost no time on a present, where copying took about a millisecond of its core for every frame, and the app more than doubles its frame rate. Frame time barely moves: the desktop still reads the pixels once when it draws a frame, only now from the shared pages, and it draws at most one frame per present. The desktop test (`make test-gui`), whose apps now all present through shared surfaces:

  | | before | after |
  |---|---|---|
  | frame time: median, 95th, worst | 5.2 ms, 29.7 ms, 242 ms | 5.1 ms, 26.0 ms, 4.7 s |
  | input to screen: median, 95th, worst | 11.4 ms, 37.2 ms, 245 ms | 12.0 ms, 38.3 ms, 142 ms |
  | memory at logout: kernel heap, programs | 45.9 MB, 26.5 MB | 61.0 MB, 41.4 MB |

  The worst frame is a window zooming to full screen: the desktop draws the window's display-engine plane again at its new size on one core, which takes 0.9 to 1.4 s in QEMU for a 1272x612 plane. That code is unchanged, and zooming the test app's window gives the same slow frame without shared surfaces (5.7 s at worst). Memory is the cost: each window now has two buffers, mapped into the app and counted there, where the copy kept one picture in the kernel, so a window costs one more buffer of its size.

- **Tests.** `make test-surf BOARD=pi3 GPU=sim` boots the desktop and runs `scripts/surf`, a test app, from Terminal:
  - the benchmark above, checking the shared run copied nothing;
  - tearing: the app paints each frame red, waits 20 ms, paints it blue or green and swaps, while a second thread changes the window title every 7 ms, so the desktop redraws the whole window at random moments in the middle of frames. Ten screenshots must show no red. The same run drawing into the buffer on screen shows red in nearly every screenshot, so the check can see tearing;
  - resizing: the app zooms its window five times, drawing marks in its corners, and the marks must land in the corners of the zoomed window;
  - misuse: bad sizes, strides, indexes, rectangles and windows are refused, unmapping the surface doesn't break the window, and switching to present and back works;
  - a crash: the app shows a few frames, half-draws the next and writes to address 8; the window goes, the process ends with status 139 and the desktop carries on;
  - many windows: two copies of the app with eight windows each, all redrawing, all shared;
  - at the end the kernel heap must be back within 3 MB of where it was after login, and the simulated display engine must agree with the CPU compositor throughout.
  - `make shot-gears` also checks that Gears presented without a single copy.
- **Display engine.** The HVS planes still show the window's picture, which the desktop draws from the shared buffer with the frame and rounded corners. Scanning a full-screen or topmost app's buffer out as its own plane, with no read at all, is not done. It needs:
  - the two buffers physically contiguous and below 1 GB on the Pi 3B (shared objects are separate 4 KB pages today), allocated from the DMA pool or a carve-out, with a per-app limit;
  - a cache clean of the changed rows before each swap, since the HVS doesn't snoop the ARM caches;
  - the swap to return the old buffer only after the display list using it has been replaced (`gpu::wait`), so the app waits up to a frame instead of getting it back at once;
  - the corners, shadow and title bar as separate planes, or only windows with none (full screen);
  - a fallback to the window picture whenever the plane can't be used (scaling, translucency, overlap with popups).
  The Pi 3B and Pi 5 have HVS paths in `src/gpu.rs`, so it would be tested on those; nothing of it runs in QEMU beyond `gpu-sim`'s checks.
- **On hardware.** Not run on a Pi yet. Nothing in the path is board-specific: the buffers are ordinary kernel pages and the desktop reads them with the CPU. To check on a Pi 3B, 4 or 5: copy `surftest.app` (`cd scripts/surf && bramble-app build --release`) to the card's `Applications`, log in, and in Terminal run `desktop stats reset`, `/Applications/surftest.app bench 8 --copy`, `desktop stats`, then the same without `--copy`, and compare the "window presents" lines; then `/Applications/surftest.app tear 10` and watch for red flashes (there should be none), and `/Applications/surftest.app tear 10 --single`, which should flash red.

### Stage 2

- **`/proc`.** The kernel serves Linux-style text files, made fresh on each open. They are read-only and served from the kernel, not stored.
  - `/proc/stat`, `meminfo`, `uptime`, `loadavg`, `cpuinfo`, `mounts`, `version`, `net/dev`.
  - `/proc/net/if_inet` is Bramble's own: one line per interface with its IPv4 address and prefix.
  - Each process has a folder with `stat`, `status`, `schedstat` (CPU time in nanoseconds), `comm` and `cmdline`. `status` adds two Bramble lines, `Kind` (Kernel, Shell, Program or App) and `User`.
  - `meminfo` adds `KernelImage`, `KernelHeap` and `DmaPool`. `mounts` gives each volume's name as `label=` in its options.
  - `/proc/self` is not there yet, apart from the existing `/proc/self/fd`.
  - Programs read them with the usual calls (open, read, `getdents64`, `lseek`, `fstat`). The shell's `cat` reads them too; `ls /proc` doesn't list them yet.
- **`kill` from desktop apps.** A desktop app can send `SIGTERM`, `SIGINT` or `SIGHUP` (quit politely, as Cmd+Q does) or `SIGKILL` (force quit) to another desktop app of the same user; root can signal any desktop app. Other processes are refused with `EPERM`.
- **Activity Monitor is an app.** `sdk/apps/activity` replaces `src/desktop/monitor.rs`, keeping its look, tabs, sorting, search, graphs and log lines. It reads everything from `/proc` and `statfs`, and quits apps with `kill`.
  - It is built with the system apps and published at boot as `/System/Applications/activity.app`. Launchpad lists that folder first.
  - It keeps its place in the Dock and the Utilities folder, and opens from Spotlight and the Apple menu. Opening an app that's already running brings its window back, as a Dock click does.
  - It has a File menu with Quit Process and Force Quit Process, and a View menu for the tabs.
  - The apps test reads `/proc` in the Terminal, quits Calculator from Activity Monitor, then force quits Activity Monitor from its own menu and checks the desktop carries on.
- **Terminal is an app.** `sdk/apps/terminal` replaces `src/desktop/term.rs`, with the same emulator, schemes, fonts, selection, copy and paste.
  - A new call, `TERM_SHELL`, asks the kernel for a login shell on a fresh pty and returns its master. It needs the `shell` permission. The shell runs as a kernel service, so it still writes to the UART in QEMU.
  - `WIN_EVENT` can also wait on up to 16 file descriptors, so the app wakes when a shell writes. `WIN_STYLE` makes a window see-through for the opacity setting.
  - Tabs are drawn by the app, as macOS Terminal does: Cmd+T, Cmd+W, Ctrl+Tab and Cmd+Shift+[ ].
  - Its settings moved from System Settings to its own window (Cmd+,), saved in `~/Library/Preferences/Terminal.conf`. Old settings are not carried over.
  - Reboot and shutdown typed in a Terminal tab are handed to the desktop, which asks as before.
- **Built-in apps can't be removed.** An app with `removable = false` in its `Bramble.toml` can't be deleted, moved or replaced while it sits in `/Applications` or `/System/Applications`. Copies elsewhere can.
- **Shared drawing crate.** `sdk/crates/bramble-draw` (no_std + alloc) holds the surface, fonts, theme, metrics, widgets, art, brand and date code, so the kernel desktop and the apps draw the same way. Apps load the fonts from `/System/Library/Fonts`.
- **`/proc/bramble`.** `desktop` gives the theme, accent and time zone; `sysinfo` gives System Information's cards as tab-separated lines; `report` gives the plain-text report.
- **`DESK_OPEN` (1038).** An app asks the desktop to open `settings:<pane>` or `app:<title>`.
- **Calendar, System Information and About are apps.** `sdk/apps/calendar`, `sdk/apps/sysinfo` and `sdk/apps/about` replace the kernel windows. About is hidden from Launchpad and opens from the Apple menu.
- **System Settings is an app.** `sdk/apps/settings` has all thirteen panes. It reads and changes the system through `DESK_CTL` (1039, `src/shell/ctl.rs`), with the same admin rules as before; other apps open a pane with `DESK_OPEN` `settings:<pane>`.
- **Files is an app.** `sdk/apps/files` takes Get Info, Quick Look and the slideshow with it, and decodes pictures itself. Volumes, eject, First Aid, Open With and wallpapers go through `DESK_CTL` verbs starting with `files ` (`src/shell/ctl_files.rs`); `DESK_OPEN` `open:<path>` opens a file with its app. The desktop keeps its own icons, the Bin and drag and drop.
- **Disk Utility is an app.** `sdk/apps/diskutil` lists the disks and their volumes, mounts and ejects, runs First Aid and erases a disk. An erase is the kernel's `install -e`: it asks for an administrator's password, shows what would be lost and wants the confirmation text back. The disk Bramble started from is never offered.
- **Every window is now a client window.** The kernel desktop draws only the menu bar, Dock, Launchpad, Spotlight, desktop icons and window frames. Bramble 0.6.0 is the first version with no app windows inside the kernel.
- **File icons.** `bramble_draw::fileicons` draws 30 document kinds by extension, for Files and the desktop; `tools/iconsheet` renders a contact sheet of them.

### Threads on all cores

For Stage 3's "Speed" step: the threads of one process must run on every core at once. Measured first, then fixed in the scheduler (`src/smp.rs`, `src/shell/group.rs`, `src/shell/cores.rs`).

- **How the cores are used.** Core 0 runs the kernel and answers every system call. Cores 1 to 3 run threads that core 0 hands them, in slices of up to 4 ms; a slice ends at a system call, a fault or its deadline. Core 0 also runs a thread itself between its own work.
- **Before.** `smpthreads` (`user/linux/smpthreads/main.c`, built with the SDK's `zig cc`) in QEMU with 4 cores:
  - 4 busy threads ran 2.99 times as fast as one on the virt board and 2.49 times on the Pi 3B model, never 4. While core 0 ran a thread of its own it kept it for up to 10 ms, and a thread on another core that made a system call waited all that time.
  - A thread left core 0 only after running 2 ms without a stop, so threads that work in short bursts and meet at a futex barrier took turns on core 0: 200 frames of 4 bands of 2 ms, with a barrier after each frame, ran 2.18 times as fast as one thread (2.07 on the Pi 3B model).
  - Beside 2 busy processes, 4 threads got 1.15 cores, where a fair share is 2.67.
  - `sched_getcpu` always said 0. `sched_getaffinity` said cores 0 to 2, leaving out core 3, and `sched_setaffinity` took any set and changed nothing.
- **Changed.**
  - A core that ends a slice while core 0 is running a thread interrupts it: SGI 1 through the GIC on the virt board, the Pi 4 and the Pi 5, core 0's mailbox 0 on the Pi 3B. Core 0 answers the call and goes back to its thread (`smp::run_local`).
  - A thread whose process has another thread running or ready goes to a free core at once, so a futex wake spreads threads over the cores instead of queueing them on core 0. A process with one thread keeps the old rule, so short commands still answer their system calls without crossing cores.
  - `sched_setaffinity` and `pthread_setaffinity_np` pin a thread to a set of cores, by thread id within its process group. Cores that aren't there are dropped from the set; a set with none left gives `EINVAL`, an unknown thread `ESRCH`, a process outside the group `EPERM`. A pinned thread waits for a core in its set. New threads and children inherit the set, and `execve` keeps it.
  - `sched_getaffinity` gives the thread's set, all 4 cores by default, so musl's `sysconf(_SC_NPROCESSORS_ONLN)` and Rust's `available_parallelism` count 4. Desktop apps run only on cores 1 to 3 and still get three, now with their real numbers.
  - `sched_getcpu` gives the core the thread last ran on.
- **After**, same runs:

  | | virt, before | virt, after | Pi 3B model, before | Pi 3B model, after |
  |---|---|---|---|---|
  | 4 busy threads against 1 | 2.99x | 3.91x | 2.49x | 3.83x |
  | cores busy | 2.99 | 3.93 | 2.63 | 3.88 |
  | 200 frames of 4 bands, barrier each frame | 2.18x | 3.73x | 2.07x | 3.80x |
  | 4 threads beside 2 busy processes (fair: 2.67) | 1.15 cores | 2.25 cores | 1.20 cores | 2.27 cores |
  | cores `sched_getcpu` saw | 0 | 0 to 3 | 0 | 0 to 3 |

- **Cost.** None measured on one thread, on I/O or on the desktop. Each pair below ran in turn or side by side on the same busy Mac, so the numbers compare runs, not speeds:
  - virt board, kernel start-up (`ready in`), median of 5: 215.5 ms before, 213.5 ms after;
  - virt board, system call round trip, three runs each: 6.24 to 6.30 µs before, 6.25 to 6.35 µs after; `hello.app` from command to prompt 0.82 ms before, 0.82 to 0.84 ms after;
  - `make test-gui BOARD=pi3 GPU=sim`, three pairs: frame time median 3.2 to 3.4 ms and 95th 18.2 to 20.5 ms before, 3.2 to 3.5 ms and 18.1 to 21.0 ms after; input to screen 10.7 ms median both.
  Core 0 skips the wake handshake when no other core is running a thread. Threads keep the old choice of core (a free core that already holds their memory map, else the lowest free core): a version that sent each thread back to the core it last ran on spread the desktop apps over two cores and slowed frames in QEMU.
- **Test.** `make test-smpthreads` (`BOARD=virt` or `pi3`, `scripts/smpthreads-test.py`) runs `smpthreads` from the shell and fails unless:
  - 4 busy threads run at least 3 times as fast as one, and `sched_getcpu` sees more than one core;
  - a thread pinned to each core in turn is seen only there, two threads pinned to one core take at least 1.5 times as long as two free ones, the main thread can be pinned, a missing core gives `EINVAL`, an unknown thread `ESRCH`, and `pthread_setaffinity_np` moves another thread;
  - the banded frames run at least 2.5 times as fast on 4 threads;
  - 4 threads beside 2 busy processes keep at least 60% of a fair share busy.
- **On hardware.** Not run on a Pi yet: the Pi 3B mailbox interrupt and the Pi 4 and Pi 5 SGI are tested only in QEMU. To check on a Pi 3B, 4 or 5: the boot log should say `smp: 4 of 4 cores online, 3 run apps`. Copy `build/smpthreads-apps/smpthreads.app` (made by `make test-smpthreads`) to the card's `Applications`, log in and, in Terminal or at the console, run `/Applications/smpthreads.app bench 4 1500 3`, `pin`, `bands 4 200 2000 2.5` and `crowd 2 4 1500`. Each should end with `all ok`: `bench` should report a speedup close to 4 and `cores used 0xf`, `bands` a speedup close to 4, and `crowd` at least 1.6 cores busy.
- **Not done.**
  - Threads beside busy processes get 2.2 to 2.3 of a fair 2.67 cores: the round robin doesn't count how long each thread ran.
  - System calls are still answered one at a time on core 0, so threads that make many calls queue there.
  - Desktop apps still run only on cores 1 to 3.
  - No `/proc/PID/task` and no per-thread CPU clocks.

### Stage 3

- **The window server.** `system/windowserver` is a user program, built like `system/launchd` and installed as `/System/Library/CoreServices/windowserver.app`. It holds everything `src/desktop` had left: the compositor and its display-engine planes, the window manager, animations, the Dock, menu bar, Launchpad, Spotlight, desktop icons, the Bin, drag and drop and the login screen. Its compositing threads (up to four) draw in bands, as the kernel desktop did.
- **Started by launchd.** `com.bramble.windowserver` in `/System/Library/LaunchDaemons` has `RunAtLoad`, `KeepAlive` (`SuccessfulExit` false) and a new key, `RestartLimit` 3: after three failed exits within 60 seconds launchd logs "Service failed 3 times within 60 seconds; not starting it again." and leaves it stopped. `launchctl kickstart system/com.bramble.windowserver` starts it again. The server exits 0 when there is no screen or another server is running, so launchd doesn't restart it for that.
- **The kernel has no `src/desktop`.** It boots behind the boot logo (see [Starting up](shutdown.md#starting-up)) into launchd. If `windowserver.app` or its plist is missing, it says so and the text console takes the screen with the boot log so far. What the kernel kept moved out of the folder: the settings file to `src/prefs.rs`; the decoder helper, `desktop stats`, System Information's facts and file associations to `src/winserver/`.
- **The kernel's side (`src/winserver`).** Calls 1050 to 1056. Only a process started from `windowserver.app` by launchd as root gets the `PERM_SERVER` right; everyone else gets `EPERM`.
  - `WS_HELLO` (1050) claims the screen and answers with its size, the board and the doorbell, a futex page the kernel rings when there is input, a window message or a finished picture. Its other operations read and write the settings, the menu bar's status (volume, Wi-Fi, Bluetooth, drives, notices), run the status menus' actions as the logged-in user, write a log line, report frame times for `desktop stats` and ask for a restart or shutdown.
  - `WS_DISPLAY` (1051) allocates physically contiguous display buffers from the kernel heap, flushes changed rows to the screen and hands the display engine a list of planes, each checked to lie inside a buffer the server owns.
  - `WS_CURSOR` (1052) sets the pointer's picture and whether it shows. The kernel moves the pointer itself from mouse input, so it keeps moving while the server is busy or restarting.
  - `WS_INPUT` (1053) takes keys, shortcuts, the power key and mouse events in the order they arrived. While the server holds input, the serial console and SSH still have their own.
  - `WS_LOGIN` (1054) lists accounts, checks a password in the kernel, logs out, and says who is logged in, so a restarted server goes straight back to that user's desktop.
  - `WS_RELAY` (1055) is the window protocol: the kernel keeps each app's windows, surfaces, menus and drag state, and passes them to the server as messages; the server sends back events, opens files, drops, quits and window positions.
  - `WS_PICTURE` (1056) asks the kernel's decoder helper for a wallpaper or an app icon. The answer comes later and rings the doorbell, so the server never waits on the helper.
- **Windows survive a restart.** Window surfaces belong to the apps and the kernel keeps each window's last position, size and minimised state. A new server gets every app, window, title, style, surface, menu and drop target again, puts each window back where it was, and redraws it. Apps don't notice. A drag in progress is dropped. While no server runs, the kernel keeps the last picture on the screen for up to 4 seconds, then gives the screen to the text console, which shows the log so far.
- **Ordering.** The kernel prints an app's log lines only after the server has taken the window messages that app sent before them, so the log reads in the order things happened, as it did with the kernel desktop. Input keeps its order across keys, shortcuts and the mouse; before, a fetch handled all keys first, so text typed straight after Cmd+Space could reach the app behind Spotlight when the desktop was busy.
- **Shutdown.** The kernel draws the shutdown and restart screen with its progress bar itself, after the server has let go of the screen, so it still shows when the server has crashed.
- **Tests.**
  - `make test-winserver` runs two parts. On `virt`, the calls test runs a test server under launchd: password checks (a wrong password refused, no hashes leaving the kernel), the relay with an app's windows, surfaces, menus and clipboard, and display calls refusing buffers the server doesn't own. Every call is refused to a window app, to root running the real server from a shell, to another program launchd starts as root, and to a program the server starts. On the Pi 3B model with `GPU=sim`, the restart test logs in, opens an SSH session, starts dragging the Terminal window and kills the server with `launchctl kill KILL`. It checks that a new server is serving within two seconds, with the same window, at the same size, where the drag left it, drawn on the screen; that SSH still answers; that two more kills make launchd stop and the text console take over; that `kickstart` brings the desktop back; that `desktop stats` works over SSH; and that the simulated display engine matched the CPU compositor throughout.
  - `make test-gui`, `test-gui-apps`, `test-launchd-gui`, `test-wayland`, `test-surf` and `shot-gears` all run with the server.
  - `make test-surf` takes each many-window app's last line and its end in either order; they come from different processes, so the order isn't fixed.
- **Measured.** The desktop test in QEMU (Pi 3B model, 10 December), compared with Stage 0. As in Stage 0, these are for spotting regressions, not real speeds:

  | | Stage 0 | Stage 3, simulated display engine | Stage 3, CPU compositor |
  |---|---|---|---|
  | frame time: median, 95th | 9.5 ms, 42.9 ms | 3.3 ms, 24.5 ms | 2.7 ms, 19.6 ms |
  | input to screen: median, 95th | 19.2 ms, 51.3 ms | 10.2 ms, 37.2 ms | 9.2 ms, 49.3 ms |
  | kernel heap at logout | 23.6 MB | 67.1 MB | 58.9 MB |

  Frame and input times hold. The kernel heap does not: most of the growth came before the server, from shared surfaces (61.0 MB in Stage 1's table) and the rest of Stages 1 and 2, which left it at 61 to 63.5 MB. The server adds about 3.6 MB, the size of one 1280x720 screen buffer; its display buffers come from the kernel heap, as the kernel desktop's did. The server's own memory counts under programs. After a kill, the restart test saw the server serving again in 0.56 to 0.59 s over two runs. The kernel's `src` went from 107,700 lines before this stage to 99,600; the server is 9,900.
- **Not tested on real hardware.** The server on a Pi 3B, 4 or 5 card: launchd starting it, the display engine taking its planes and the cursor's slot, cache cleaning of the display buffers it draws into, and a restart. Nothing runs before the MMU and console are up that didn't before, and a missing or failing server leaves the text console on the screen. Numbers from the Pi 3B and the Pi 5 are still to do.
- **Scheduling.** The server's compositing threads are ordinary threads of its process, so they share cores 1 to 3 with the apps. System calls, the server's included, are still answered one at a time on core 0.

### Display engine planes without flicker

- **The fault.** On a Pi 5 with the display engine on, the minimise, restore and zoom animations flickered, and so did the pointer. The HVS reads each plane line by line while it scans out, and it walks the display list during the frame, keeping its working state for each plane in the list's context words. Three things changed memory it was reading:
  - the server redrew each changed plane in the one buffer the HVS was showing: `render_plane` cleared the changed rectangles to transparent and drew them again, so a frame could catch the plane cleared or half drawn. The animation plane is redrawn whole on every frame, the Dock while it magnifies, the menu bar when the clock or the focused app changes;
  - the kernel moved the pointer by rewriting its words in the display list the HVS was reading, context words included, so the pointer could tear, or the HVS could read the rest of the frame from a wrong address;
  - a new pointer picture went into the other of two buffers even when the list on screen still showed that one.
  `gpu-sim` in QEMU copied whole frames at the moment a list was set, so it could not see any of this.
- **The kernel (`src/gpu.rs`).** Three display list areas instead of two. Every list, a frame from the server or a pointer move, is written into the area that is neither on screen nor waiting in the list register, and then the register is set; the HVS takes it at the next frame start, so it never reads a list being written. A pointer move writes a whole new list from the planes last shown, with the same pixel memory (UPM) layout on the Pi 5 as a frame from the server, and a move that leaves the pointer where it was writes nothing. Only the newest list is taken at each frame start, so moves within a frame cost the CPU a few dozen word writes each and the HVS nothing.
  - Showing no longer waits for the previous list to be taken, so core 0 never spins on the display engine while presenting. `gpu::wait` still spins, but only when the engine is switched off, for `gpu test` and when the server lets go of the screen. A list not taken within 100 ms fails the health check, which puts the desktop back on the CPU, as a slow take did before.
  - Lists are numbered. `WS_DISPLAY` `D_PLANES` (3) returns the number of the list it wrote, and a new operation, `D_LIVE` (7), returns the number of the list on screen: no list numbered below it is read any more. Freed and replaced display buffers are let go once the list that dropped them is on screen, rather than after a spin.
  - The pointer has three picture buffers, and a new picture goes into one that no list on screen or waiting shows.
- **The server (`system/windowserver/src/desktop/planes.rs`).** Each plane has its picture and a spare. A change is drawn into the spare: first the rectangles the last change drew into the picture are copied across (unless this change covers them), then the change is drawn, the two swap and the plane is shown as fresh, so the kernel cleans the cache over the whole buffer. The spare is drawn into only once `D_LIVE` has reached the list that stopped showing it; until then the change waits and the server tries again 2 ms later. The spare is made the first time a plane changes, so a plane costs one more buffer of its size from then on (an animation of a full-screen window, two screens).
- **Not fixed.** The bottom layer is the firmware's framebuffer, into which the kernel copies changed rows with the CPU while it is being scanned out (`D_FLUSH`). That can tear, a line between the old and new picture for one frame where something under the planes changes, but it doesn't flicker. Avoiding it needs the server's screen buffer shown as a plane of its own and double-buffered, which costs two screen-sized buffers. The checker below leaves that layer out.
- **The checker.** `gpu-sim` now takes the list register every 16.7 ms, as a 60 Hz display does, and keeps the list that is on screen until then. When it takes a list, it records the list's words and a checksum of every plane picture the list shows, apart from the framebuffer. At the next frame start it checks them again. Any change is a `gpu: sim flicker:` line in the log (the first 20) and is counted. `desktop stats` and the stats at logout end with a line such as `display engine sim: 857 frames watched, 386 with 4 or more planes, 3004 plane checks, 0 changes on screen (0 to the display list, 0 to plane pictures)`. The picture QEMU shows still follows the newest list at once, so the comparison with the CPU compositor is unchanged.
- **Test.** `make test-flicker` (Pi 3B model, `GPU=sim`). The test logs in and runs `clatency` (`user/linux/clatency`, a C program that calls `getppid` and the clock in a loop and reports the gaps between calls), first for 4 s at rest and then for 45 s while the desktop is busy. Meanwhile it sweeps the pointer over the Terminal, the menu bar and the Dock, magnifies the Dock, zooms the Terminal with its green button, minimises the zoomed window and restores it from the Dock, zooms it back by double-clicking its title bar, drags it, opens Calendar from the Dock and minimises and restores it twice, moving the pointer through every animation. It then logs out and fails if the checker saw any change, or fewer than 20 frames with 4 or more planes. `make test-winserver` adds a host test that a new pointer picture skips the buffer the display engine still reads.
- **Measured.** QEMU raspi3b on a busy Mac, one run each. "Before" is 0.25.0 with only the checker added, and a count of the time core 0 spent in `settle` (in scratch builds, not in the patch). The 30 Hz runs set the simulated frame to 33.3 ms, as a display at 30 Hz would.

  | | before, 60 Hz | after, 60 Hz | before, 30 Hz | after, 30 Hz |
  |---|---|---|---|---|
  | `make test-flicker` | fails | passes | fails | passes |
  | changes on screen: display list, plane pictures | 409, 34 | 0, 0 | 304, 34 | 0, 0 |
  | frames watched (with 4 or more planes) | 756 (333) | 857 (386) | 555 (235) | 593 (264) |
  | core 0 waiting for the display engine: times, total, worst | 119, 0.88 ms, 0.38 ms | none | 115, 0.39 ms, 0.02 ms | none |
  | `clatency` while busy: median, 99th, worst | 6 µs, 22 µs, 62 ms | 6 µs, 21 µs, 36 ms | 6 µs, 20 µs, 68 ms | 7 µs, 25 µs, 60 ms |
  | `clatency` gaps over 2 ms, in all | 591, 4.1 s | 638, 3.3 s | 608, 4.3 s | 815, 4.5 s |
  | frame time: median, 95th, worst | 0.1 ms, 123 ms, 327 ms | 0.2 ms, 117 ms, 349 ms | 0.1 ms, 129 ms, 458 ms | 0.2 ms, 111 ms, 442 ms |

  Before, the checker caught the pointer moves rewriting the list on screen and the menu bar, Dock and animation planes being redrawn while shown; after, nothing. Waiting for the display engine cost core 0 under a millisecond in the whole minute, even at 30 Hz, because the server's frames in QEMU are seldom less than a display frame apart. It is not what stalls other programs: the busy `clatency` runs see the same few hundred gaps over 2 ms before and after. On hardware the server draws much faster than in QEMU, and with a display slower than 60 Hz a present could have spun for up to the rest of the display's frame; that wait is now gone. The pause of a few seconds seen on the Pi 5 during animations did not show up in QEMU and is not explained by this.
- **On hardware.** Not run on a Pi yet. To check on a Pi 5 and a Pi 3B with a mouse and a 60 Hz monitor:
  1. Copy `build/sdcard` (`make sdcard`) to the card and boot. The log (`dmesg`, or `bramble/gpu.txt` on the card) should have `desktop: composited by the display engine` and `windowserver: display engine report saved to bramble/gpu.txt`, and no `desktop: back to CPU compositing`.
  2. Log in as root and run `gpu` in Terminal. The channel line should say `running`, show about 6 frames in 0.1 s, and give the list at one of three words 320 apart near the top of list memory (for example 3136, 3456 and 3776 with 4096 words). Run it a few times, moving the mouse in between: the word should move among the three.
  3. Minimise a window (Cmd+M) and restore it from the Dock ten times, zoom one with the green button and back, minimise a zoomed window. The window must shrink and grow smoothly: no frame where it vanishes, goes see-through, shows a band of desktop or a stale picture.
  4. Move the pointer quickly in circles over windows, the Dock (magnifying it) and an animation, and across window edges and text so its shape keeps changing. There must be no pointer split in two, no stripes or noise beside it and no wrong shape for a frame.
  5. Drag a window about and open menus and Spotlight: none of them may flicker. A one-frame tear in the desktop under them can still happen (see "Not fixed").
  6. Copy `build/flicker/apps/clatency.app` (made by `make test-flicker`) to the card's `Applications`. Run `/Applications/clatency.app 5 idle`, then `/Applications/clatency.app 30 busy` and do step 3 in another window while it runs. Compare the two lines; with a monitor at 50 or 30 Hz too, if one is at hand.
  7. Afterwards `dmesg | grep -i "display"` should not show `did not take the new display list` or `back to CPU compositing`, and `desktop stats` should still say `composited by the display engine`.
  The Pi 4 composites on the CPU and is unchanged.
