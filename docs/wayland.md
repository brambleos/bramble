# Wayland

Ported Linux GUI programs open windows through a Wayland compositor bridge, `wayland.app` (`system/wayland`). It is an ordinary app with the `window` permission: it listens on `$XDG_RUNTIME_DIR/wayland-0`, turns every xdg toplevel into a real Bramble window, and draws the clients' shared-memory buffers into those windows with the present system call. Bramble draws the frame, title bar, buttons and menus, so clients are told to use server-side decorations.

| What | State | Code |
|---|---|---|
| Wire protocol, objects, fd passing (SCM_RIGHTS) | done, written from the protocol XML (MIT) | `system/wayland/src/wire.rs`, `client.rs` |
| wl_compositor 6, wl_region, wl_subcompositor 1 (sync and desync subsurfaces) | done | `bridge.rs`, `surface.rs` |
| wl_shm 1 (ARGB8888, XRGB8888; pools on memfd or any shared file, `resize`) | done | `client.rs`, `sys.rs` |
| wl_output 4 (size, scale, name, description) | done | `bridge.rs` |
| wl_seat 8: keyboard with an xkb keymap made from Bramble's layout, pointer with buttons, motion and wheel (axis, axis_source, value120 or discrete) | done, see the limits below | `keymap.rs`, `bridge.rs` |
| xdg_wm_base 5: toplevel (title, app id, min and max size, maximise, fullscreen, close, wm_capabilities, configure_bounds), popup (positioner with flip, slide and resize, grabs, reposition) | done | `bridge.rs`, `surface.rs` |
| zxdg_decoration_manager_v1: always server side | done | `bridge.rs` |
| wl_data_device_manager 3: selection both ways with Bramble's clipboard (text) | done | `bridge.rs` |
| Drag and drop between Wayland clients or with Bramble | not done: `start_drag` is cancelled at once | |
| wp_viewporter, wp_fractional_scale_manager_v1 | done (nearest scaling) | `draw.rs` |
| SDL2 with its Wayland backend | done (software rendering through a wl_shm framebuffer added to SDL) | `sdk/ports/sdl2` |
| GL over Wayland (wayland-egl in `egl_bramble.c`) | left for later | |

## Starting it

The kernel sets `XDG_RUNTIME_DIR=/run/user/UID` for every process started in a login session, making the folder (mode 0700, owned by the user) the first time it is asked for, and sets `WAYLAND_DISPLAY=wayland-0` when the desktop is running. That includes the Terminal's login shell when it is zsh, so programs zsh starts inherit both. The desktop starts `/System/Library/CoreServices/wayland.app` after the login, beside the first Terminal window, if it is installed and not already running, and starts it again if it ends while the user is logged in (Quit Wayland in the Dock, `kill`, a crash); after three ends in a row each within 30 s of starting, it leaves it stopped until the next login. A client started from the Terminal, Launchpad or Files then finds the socket with no setup. `wayland.app` has no Dock icon until it owns a window, and its menu bar shows the client's app name (from `xdg_toplevel.set_app_id`) with a Window menu (Close Window ⌘W, Zoom).

## One process, many windows

A process could already own several windows; the bridge simply opens one per mapped toplevel and keeps a map from Bramble window id to client and surface. The limit on windows per process went from 8 to 32, since the bridge holds every Wayland window at once. Two small additions to the window system calls were needed, both behind new values of existing arguments so no system call was renumbered:

- `WIN_STYLE` (1037) with flag `0x400` sets the window's content size (`a2` by `a3` pixels). A Wayland client chooses its own size after a configure, and this lets the frame follow it; the desktop keeps the frame on screen and above its minimum size.
- `WIN_TITLE` (1029) with `a3 = 1` sets the app name shown in the menu bar for that window, since one bridge process speaks for several programs.

The desktop's side is in the window server, `system/windowserver/src/desktop/client.rs` (`resize`, `rename`) and `system/windowserver/src/desktop/wayland.rs` (starting the bridge); the system call side is in `src/shell/proc.rs`; the runtime folder is `src/shell/runtime.rs`; and `/proc/bramble/desktop` gained a `layout=` line so the bridge can follow keyboard layout changes.

## How it works

The bridge is single threaded. Each turn it accepts new clients, reads every client socket that is ready, sends frame callbacks every 16 ms, draws the windows that changed, writes out queued events, and waits in `WIN_EVENT` (1027) on up to 16 sockets and pipes at once (with more, it waits at most 10 ms and polls the rest).

At commit the damaged part of the buffer is copied out of the client's shared memory and the buffer is released at once, so clients can keep one buffer. A window with a single opaque surface at scale 1 is presented straight from that copy with the damage rectangles; a window with subsurfaces, popups, transparency, a viewport or a buffer scale is composited into a canvas first (premultiplied alpha, nearest scaling). Popups are drawn inside the parent window and are kept within it by the positioner rules.

Window size: the bridge tells a new toplevel `0x0` so the client picks its size, opens the window at that size, and from then on a resize by the user sends a configure with the new size in surface units, while a client that commits a different size after acknowledging the last configure has the window follow it. A client with a `wp_fractional_scale_v1` gets sizes rounded down to a step that comes to whole pixels at the current scale. Each new buffer size of a window is logged as `wayland: client N window W buffer WxH in WxH at scale S` (buffer and window in pixels). Zoom in the Window menu, or a client's own `set_maximized` or `set_fullscreen`, zooms the window and sends the maximised or fullscreen state; the green button resizes the window like a drag, so the client gets the new size without the state. Closing (the red button or ⌘W) sends `xdg_toplevel.close`. The desktop stops an app whose window is still open 2 s after a close, which would end every Wayland client at once, so a client still holding its window after 1.5 s has the Bramble window closed for it; the client stays connected and finishes in its own time (SDL's test programs, drawing one frame every few seconds under QEMU, need this).

Keyboard: Bramble delivers characters, not raw key codes, so the bridge generates an xkb keymap from the current Bramble layout (US, British, British Apple or Polish, from `sdk/crates/bramble-draw/src/keymap.rs`), with one key code per character and level, `Shift`, `Control`, `Mod1` (Alt), `Mod4` (Super) and `Mod5` (Level 3). Each key is sent as a press and release with the modifiers around it. Ctrl+letter reaches the client as Control with the letter; ⌘ shortcuts are sent as Super with the letter, apart from ⌘W, which closes the window. Repeat is done by Bramble, so `repeat_info` says 0.

Clipboard: when a client gains the keyboard it is offered Bramble's clipboard as `text/plain;charset=utf-8`, `text/plain`, `UTF8_STRING`, `TEXT` and `STRING`, and offered it again if the clipboard has changed by its next key. When a client sets a selection the bridge reads it through a pipe and puts the text on Bramble's clipboard.

## Ports and test clients

`make wayland-libs` builds libwayland 1.26.0, wayland-protocols 1.50, libxkbcommon 1.13.3 and SDL2 2.32.10 (all MIT or zlib, see `sdk/ports/README.md`). SDL is built with its Wayland video backend, which normally draws only through EGL; `sdk/ports/sdl2/SDL_waylandframebuffer.c` adds a wl_shm window framebuffer so SDL's software renderer and `SDL_GetWindowSurface` work. SDL's OSS audio backend is built and opens `/dev/dsp`, falling back to the dummy driver when it is missing. SDL needs no `WAYLAND_DISPLAY`; it picks Wayland because it is the only video driver built besides the dummy and offscreen ones.

`make wayland-clients` builds `build/wayland/apps`: `wlhello` (`sdk/ports/wayland/clients/wlhello.c`), a small wl_shm client that logs its keymap, configures, clicks, typed text, copies and pastes, and SDL's `testdraw2` and `testsprite2`.

## GL over Wayland

Not done. Mesa's EGL here has only the Bramble platform (`egl_bramble.c`). A Wayland platform would take `wl_egl_window` from libwayland's `wayland-egl` (already built) and, on each swap, copy the softpipe back buffer into a wl_shm buffer, attach it, damage it and commit; `EGL_EXT_platform_wayland` and `eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, wl_display)` would select it. SDL would then be rebuilt with `SDL_VIDEO_OPENGL_EGL` on. Until then GL programs should use the Bramble EGL platform directly (`docs/gl.md`).

## Limits

- Keys are press and release together: there is no key held down, so games that read key state from `wl_keyboard` see taps. Keys Bramble keeps for itself (Alt+letter for the menus, the function keys, ⌘ shortcuts the desktop uses) never reach clients.
- The pointer gets `enter` when it moves into a window but no `leave` when it moves out to the desktop, only when it enters another Wayland window, since Bramble sends no event for that.
- ⌘Q quits the bridge and so closes every Wayland window; a client's own Quit should be used.
- No cursor shapes (`wl_pointer.set_cursor` is accepted and ignored), no drag and drop, no primary selection, no text input or input method protocols, no `xdg_activation`, no layer shell.
- Popups cannot go outside the parent window.
- There are no X11 locale or Compose files, so SDL and other xkbcommon users log `couldn't find a Compose file`; this is harmless, since Bramble's layouts deliver finished characters and have no dead keys.
- `foot` and other real programs were not ported: foot needs fcft, pixman, tllist and fontconfig built for Wayland, which is more than this change.

## Tests

- `make test-wayland BOARD=pi3 GPU=sim` boots the desktop under QEMU (raspi3b), logs in, checks the bridge listens on `/run/user/0/wayland-0`, and then: puts 42 on the clipboard with Calculator; starts `wlhello` from the Terminal and checks it gets a Bramble window with Bramble's title bar and its own pixels, server-side decorations, a keymap libxkbcommon accepts and the keyboard; pastes 42 into it; clicks in it (checking the position) and types; resizes it by the corner and checks the client is told the new size and fills it; copies from it; closes it with the red button, checking it ends cleanly; pastes its text in the Terminal; and runs SDL's `testdraw2`, checks it draws, and closes it with ⌘W. It fails if any window was force closed or the bridge stopped. `BRAMBLE_SHOTS=DIR` keeps the screenshots. It also runs the bridge's unit tests on the host (wire format, keymaps for US, UK and Polish, positioner rules, pending state, blending and scaling, app names).

## Testing on hardware

Not tested on a real Pi. The bridge is a normal app, so nothing in it depends on the board, but speed does. On a Pi 3B, 4 or 5 with the desktop:

1. Copy `build/wayland/apps/wlhello.app`, `testdraw2.app` and `testsprite2.app` to `/Applications` (or install them from a package) and log in.
2. In the Terminal, `echo $XDG_RUNTIME_DIR $WAYLAND_DISPLAY` should print `/run/user/UID wayland-0`, and `ls -l $XDG_RUNTIME_DIR` should show the `wayland-0` socket.
3. Run `/Applications/wlhello.app`: a teal window titled "Wayland hello" with Bramble's frame should open, the Terminal should print `wlhello: keymap ok`, clicks should draw a mark, typing then Return should print the text, and Ctrl+C then ⌘V in the Terminal should paste "wayland says hi".
4. Drag its corner and check it fills the new size; choose Window > Zoom and check it fills the screen area.
5. Run `/Applications/testsprite2.app` and check the sprites move smoothly; note the frame rate it prints when closed.
6. Switch the keyboard layout in Settings, type in `wlhello` and check the characters still match.
7. Close each window with the red button and with ⌘W, and check `ps` shows no client left behind.
