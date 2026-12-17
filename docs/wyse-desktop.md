# The desktop on the Wyse 5070 (stage 4.1)

Stage-4 item 1: the window server on the firmware framebuffer, composited on
the CPU across all four cores, the way the Pi 3 runs with its display engine
off. Read this with docs/userspace-x86.md (the userland x86_64 build) — the
windowserver, wayland bridge and the GUI apps already build and pack as
x86_64; nothing in this file changes them.

## 1. How the window server picks its backend today

`system/windowserver/src/desktop/mod.rs:930`, at desktop setup:

    match display::engine_start() {
        Ok(())  => { d.gpu = true;  "desktop: composited by the display engine" }
        Err(why) =>            "desktop: composited on the CPU: {why}"       }

- `engine_start()` is `WS_DISPLAY(D_ENGINE)` — a kernel private call
  (`system/windowserver/src/desktop/display.rs`). The kernel side is
  `src/winserver/mod.rs` (WS_HELLO 1050, WS_DISPLAY 1051, WS_CURSOR 1052,
  WS_INPUT 1053, WS_LOGIN 1054, WS_RELAY 1055, WS_PICTURE 1056).
- With the engine on (Pi 4/5 display engine), `frame()` presents planes:
  `display::show(&planes)` → `D_PLANES`, and the kernel scans them out.
- With the engine OFF (the Pi 3, and what the Wyse will be), the desktop
  composites on the CPU: `frame()` takes the damage rects and calls
  `draw_base(&rects, &[])` into a shadow surface, and the kernel copies the
  damaged bands into the framebuffer (`src/winserver/display.rs::blit`,
  band-split across the online cores with `smp::parallel`; the x86_64 RB
  swap of one row is already a `pshufb` SSE4.1 loop in the same file).
- The x86_64 userland needs no change for any of this: `clean()` is already
  a no-op on Intel (coherent caches), and the CPU composite path is
  arch-neutral bramble-draw code.

So "as on the Pi 3 with the display engine off" is the path the window
server already takes whenever `engine_start()` fails. The whole task is on
the kernel side: make `WS_DISPLAY` exist on the Wyse and answer with the
firmware framebuffer.

## 2. What the kernel must provide on the Wyse (all src/**, routed)

Today `src/main.rs` compiles out for wyse: `mod winserver` (line 116),
`mod cursor` (28), `mod gpu` (41) and `mod display` (31). The window
server's syscalls therefore do not exist on the Wyse; launchd starts
windowserver.app and its first `WS_HELLO` fails. Precisely:

1. **`mod winserver` un-gated for wyse.** Its one Pi-flavoured dependency is
   `src/winserver/display.rs`, which talks to `crate::gpu`:
   - `gpu::framebuffer()` → on the Wyse, the GOP `Framebuffer` that
     `entry.rs` already builds from the loader's BootInfo (fb_base, width,
     height, pitch in bytes, swap_rb from FB_BGRX). It needs to be stored
     where winserver can fetch it (entry.rs keeps it only as the console's
     screen today).
   - `gpu::active()` → `false` on the Wyse: no scanout engine, so
     `winserver/display.rs` takes its CPU path (`blit` bands into
     `fb.base`), which is the code we want.
   - `gpu::base()` → `None` (blit straight into the framebuffer, no shadow
     target switch), `gpu::scanout()` → no-op, `gpu::made()/live()` → a
     buffer-generation counter (used only to retire planes), `MAX_PLANES`
     → never reached while `!active()`.
   A ~40-line wyse `gpu` shim with those six answers, or the equivalent
   `cfg` seams in winserver/display.rs, is the whole of it.
2. **`mod cursor` un-gated (or a shim).** `src/winserver/mod.rs` calls
   `cursor::start(fb, scale)` / `stop()` / `active()` / `set_gain()` and
   exports `CURSOR_SIDE` to the window server. If `src/cursor.rs` has no
   Pi-only dependencies (it draws a sprite into the framebuffer), un-gating
   is enough; otherwise the same shim shape as gpu.
3. **Dispatch: 1050–1056 on x86_64.** The private-call table that already
   routes BRAMBLE_RUN (1024) on Intel (agent 2's user.rs /
   syscall_adapter.rs) must route the seven WS_* calls to
   `winserver::handle` exactly as the aarch64 task dispatch does. No new
   calls, same numbers.
4. **Input.** `mod input` and `mod usb` are already compiled for wyse and
   the stage-2 keyboard reaches the console; the desktop needs the same
   queue via WS_INPUT(I_TAKE), plus a pointing device (the sim adds
   usb-tablet; the boot test's device set does not — the desktop QEMU runs
   want `-device qemu-xhci -device usb-kbd -device usb-tablet`).
5. **Modes and Settings → Displays.** The GOP gives one mode
   (BootInfo fb_width/height; 1280×800 in QEMU, the panel's native on the
   real 5070). Settings' Displays pane reads the window server's status
   reply (screen/native/next/card) and hides its "Resolution when Bramble
   starts" section unless a bigger native mode exists, so one honest mode
   is enough. The panel's preferred size now comes from the firmware's EDID
   protocols at boot (section 5); what the GOP framebuffer itself carries
   stays one mode — the real panel's EDID over the Intel display aux channel
   (i915-side) remains a much later item.
6. **Vsync: there is none.** The GOP scans out whatever is in the
   framebuffer; the kernel copy path blits damage into the live framebuffer
   with no page flip — the same tearing exposure as the Pi 3 engine-off
   path, paced by FRAME_GAP_US in the desktop's frame loop. If tearing
   shows on the real panel, the fix is a shadow + blit-on-vblank via the
   panel's vblank interrupt, not a userland change.
7. **launchd wiring is done:** `com.bramble.windowserver.plist` is in the
   wyse daemons dir and windowserver.app is packed as x86_64.

## 3. Composite cost, measured

`tools/drawbench-host` runs the real bramble-draw loops on the host at
1920×1080. Native arm64 (M-series), one ordinary frame — wallpaper, one
1280×720 window, menu bar, text, flush:

| pass | ns/px | Mpx | µs |
|---|---|---|---|
| flush copy (kernel blit, 1 core) | 0.044 | 2.07 | 92 |
| flush copy (4 cores) | 0.059* | 2.07 | 123* |
| copy_from wallpaper | 0.053 | 2.07 | 109 |
| blit window (blended) | 0.349 | 0.92 | 322 |
| shadow band | 0.193 | 0.17 | 32 |
| mask menu text | 0.516 | 0.20 | 104 |
| whole ordinary frame, 1 core | | 3.6 | **677** |

\* the 4-core flush row loses to 1 core on this host because the bench's
thread spawn overhead dominates at 2 Mpx; on the target the bands are
handed to already-running cores. The bench's own "frame compose 4t" row
(0.086 ms/px-equivalent) shows the 4-core composite at ~4.6× the 1-core
rate.

For the Wyse (J4105/J5005, four Tremont cores), scaling the host ratios
conservatively 3–5× per core: an ordinary frame ~2–3.5 ms single-core, and
with the existing band split across four cores ~0.8–1.5 ms per frame —
comfortably inside a 16 ms frame budget at 60 Hz, with full-screen damage
(Launchpad, whole-desktop fades) at ~2–4 ms. The Rosetta x86_64 run of the
bench hangs on this host, so absolute goldmont numbers wait for the real
machine: the desktop already prints its own frame times (`desktop stats`,
the launchpad/dock median lines), which is the measurement that counts.

## 4. What is landed and what blocks the first boot of the desktop

Landed (stage 4.1, kernel items 1–3): `mod winserver`, `mod gpu` and
`mod cursor` are compiled on the Wyse (`src/main.rs`); `entry.rs` hands the
GOP framebuffer to `gpu::init` right after the console takes the screen;
the Wyse session loop (`src/shell/wyse.rs`) runs `winserver::poll` in its
own lap, folds `winserver::next_wake()` into the idle deadline, keeps the
console off the keyboard while the desktop owns input, and saves desktop
prefs at power-off; `Call::WinServer` is routed on Wyse (`shell/app.rs`)
and the syscalls 1050–1056 were already in the shared table. The Pi-only
status sources the window server reads (sound, Wi-Fi, Bluetooth, mailbox
clocks and thermals, the DMA pool) answer honestly as absent on the Wyse
(`winserver/status.rs`, `winserver/sysinfo.rs`, `health.rs`, `kiosk.rs`,
`splash.rs`). All five boards build; the wyse boot test reaches ready in
165 ms against a 159 ms baseline before the change — within noise, because
`winserver::poll` early-returns each pass while no window server is
registered, so there is no new per-frame core-0 work.

Still blocked: launchd dies on its first syscall (`arch_prctl`, exception
class 0x15) before it can start the window server — the x86_64 syscall
path under agent 2's repair. Once it runs, the QEMU run needs
`-device usb-kbd -device usb-tablet` added to the desktop test's device
set, a monitor `screendump` shows the login window, and the frame-time
evidence comes from `desktop stats` on the serial console.

## 5. Screen mode at boot (stage 4 step 1, landed)

`uefi/src/main.rs::screen()` finds the GOP by handle (`LocateHandleBuffer`,
ByProtocol) so the EDID protocols on the same handle are reachable, queries
every GOP mode, keeps the list, and picks in this order: the 32-bit GOP
mode matching the panel's EDID-preferred size when the EDID says and the
cap allows it, else the largest RGBX/BGRX mode within the cap, RGBX first
on ties, else the smallest 32-bit mode. The preferred size comes from
`EFI_EDID_ACTIVE_PROTOCOL` (falling back to `EFI_EDID_DISCOVERED`), first
detailed timing descriptor, parsed by `uefi/src/edid.rs::preferred`:
horizontal active = byte 2 | byte 4 high nibble << 8, vertical active =
byte 5 | byte 7 high nibble << 8 (byte 6 is vertical blanking, not
active). The parse is pure code with no EFI dependency, so the host test
crate `tools/edid-host-test` runs it against real descriptors — a real
1920×1080 RBx2 DTD, a 1280×800 panel, a 4K block refused by the cap, and
bad blocks — four tests, `cargo test` in that directory. The choice goes to the
kernel in BootInfo's fb fields as before, and the loader prints one line to
ConOut and COM1 (the tests read the 16550) with the mode list, the EDID
preferred size (or `no edid`) and the choice:

    bramble-uefi: screen modes 640x480, ..., 1920x1200, no edid, chose 1920x1200 BGRX

QEMU proof: with any of std VGA, bochs-display or virtio-gpu-pci the
24-mode list is printed and the largest mode within the cap is chosen when
no EDID is present — the no-EDID branch of the pick order. The homebrew
edk2-x86_64-code.fd this host boots does not install either EDID protocol
(HandleProtocol answers UNSUPPORTED on every GOP handle, verified for all
three devices), so the EDID branch is exercised only on firmware that
provides it — the real Wyse 5070 does, and the parsing follows spec 12.9.

The 1920×1200 cap is the compositing budget: the CPU composite on the four
Goldmont cores is measured at 1920×1080 (section 3), and every added pixel
is blit work on those cores every frame. A 4K panel then runs a GOP mode
the monitor itself scales — a known trade-off, chosen because a desktop
that composites on the CPU gets nothing out of pixels it cannot redraw in
the frame budget.

## 6. Pi-only panes on the Wyse (stage 4 step 3 part one, no change needed)

Settings asks the kernel over DESK_CTL (1039, routed ungated in
`shell/proc.rs`), and `shell/ctl.rs` already answers the Wyse honestly:
`hat`, `hatset`, `display`, `displayset`, `sound`, `wifi`, `bt` all return
`not_yet` on this board. The panes gate themselves off those replies: the
3.5-inch-screen section only draws when `supported` is 1 (it is not), the
native-resolution switch only when a bigger native mode exists (never on
the GOP), and the Sound pane shows its "No sound output" card when the
output list is empty. The windowserver's own status text (System
Information) hides the Pi hardware lines through the seams in
`winserver/status.rs` and `winserver/sysinfo.rs`. So the Pi-only panes are
already absent on the Wyse with zero userland edits.

## 7. Input for the desktop (stage 4 step 2, landed)

What works on the Wyse today (`src/usb/hid.rs`, `src/usb/mod.rs`,
`src/input.rs`):

- Keyboards: end-to-end, proven by the boot test (typed login and commands).
- Mouse detection and parsing: `hid::parse_mouse` reads the report
  descriptor (buttons bit offset, X/Y field sizes, wheel) and
  `mouse_report` feeds `input::mouse(buttons, dx, dy, wheel)`.
- SET_PROTOCOL goes out per function (report protocol when the descriptor
  parsed); boot-protocol mice keep the 3-byte fallback.
- Absolute pointing devices: `hid::Mouse` carries an `absolute` flag and
  accepts X/Y fields that are not relative (a tablet). The USB layer keeps
  the device's last position and converts each absolute report to deltas,
  so nothing downstream of `input::mouse` changes. Enumeration claims a
  HID interface with no boot subclass as a mouse candidate and drops it at
  setup when its descriptor has no mouse in it.
- The Wyse pointer position lives in `input.rs` (`moved_wyse`): deltas
  integrated and clamped to the framebuffer, because the desktop reads
  `e.x`/`e.y` as absolute.
- `input::mouse_events()` counts what reached the desktop or console; the
  `usb` command's input line reports it.

QEMU proof, one boot per device with the boot-test stick: with
`-device usb-mouse` the input line reads "1 keyboard(s), 1 mouse/mice" and
three monitor `mouse_move`s raise the pointer-event count 0 → 3; with
`-device usb-tablet` the same holds (detected as "pointing device
(absolute)"). One QEMU trap worth recording: the monitor's `mouse_move`
sends relative events only, and with `-display none` nothing converts them
for an absolute device — a tablet sees nothing. Absolute proof needs QMP:
`input-send-event` with `abs` axes and `btn` reaches the tablet, whose
reports then parse as absolute positions (x=400, y=300 observed in the
report bytes) and drive the same counter.

