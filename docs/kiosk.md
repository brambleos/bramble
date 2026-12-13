# Kiosk mode

In kiosk mode Bramble starts one app full screen when the computer starts, logged in as a chosen user, for a display board, a sign-in screen or a web page on a wall. There is no login window, menu bar, Dock, Launchpad, Spotlight, desktop icons, window frame, Cmd-Tab, Cmd-Q, Force Quit or notification banners. The pointer hides after 3 s without movement and comes back when the mouse moves; clicks and touches still reach the app. The screen stays on.

If the app quits or crashes it is started again: after 0.5 s the first time, then 1, 2, 4 … up to 60 s while it keeps ending within 30 s of starting. From the third quick end in a row the screen shows the Bramble logo on black with "Restarting" until the app is back, never the desktop or a text console. Each restart is logged on the serial console and in the system log as a `kiosk:` line with the status, the delay and the count. If the app is still running but has shown no window for 30 s (300 s for a Wayland client, which may be slow to start) it is quit so that it starts again.

## Setting it up

In System Settings › Users & Groups › Kiosk Mode:

- **Kiosk mode** turns it on or off.
- **App** is chosen from the installed apps with windows and the Wayland clients shown in the Launchpad, such as the Browser (Choose…).
- **Arguments** go to the app, such as a web address. Separate them with spaces; put one with spaces in double quotes.
- **Log in as** is the user the app runs as. That user is logged in without a password, so make a standard user for the kiosk rather than using root.
- **Keep the screen on** is on by default. Turned off, the picture goes black after 600 s without input (change the time with `kioskctl screen off SECONDS`) and the next key, click or touch brings it back without reaching the app.

Each change asks for your password and needs an administrator; others see the settings but cannot change them. Changes take effect at the next start, and Restart Now restarts at once. Screen rotation is not offered because Bramble does not rotate the screen.

The settings are kept on the SD card in `bramble/kiosk.txt`, which only the system can reach:

```
kiosk = on
app = /Packages/cog.app
argument = https://example.com/board
user = display
keep screen on = on
screen off after = 600
end
```

If the app is gone or the user deleted, the computer starts to the normal login window and logs why (`kiosk: on, but not started: …`).

## A time and weather board

Glance, a built-in app, shows the time, the date and the weather forecast for a chosen place and fits itself to any screen, from a 480x320 panel to 4K. Choose it with `sudo kioskctl app Glance`. With no keyboard, a long press anywhere on the board or a tap on the gear in the corner opens its settings (place, units, 12 or 24-hour time, seconds and which sections show).

## Wayland apps and the Browser

The app can be a Wayland client, such as the Browser (Cog on WPE WebKit, `pkg install browser`). An app without the `window` permission is taken to be one. Kiosk mode then starts the Wayland bridge (`wayland.app`) first, waits until its socket is there, and starts the app straight away with its arguments, with no Terminal window. The app runs as an ordinary program, as it would from the Terminal, not in the smaller layer that window apps run in, so a client made of several processes, such as Cog with its web and network processes, works. The bridge gives the app's window the whole screen with no frame. For a web page on a wall:

```
sudo kioskctl app Browser
sudo kioskctl args https://example.com/board
sudo kioskctl user display
sudo kioskctl on
```

If the app quits or crashes it is started again on the same bridge. If the bridge stops, the app is quit as well and both start again. Command-L, which shows the Browser's address bar, does nothing in kiosk mode, so people cannot type their way to other sites; links on the page still work. The Launchpad lists only the Wayland clients that ask to be shown there; any other one can be chosen with `kioskctl app` and its full path.

## Ways out

- **Control-Option-Command-K** (Ctrl+Alt+Windows+K on a PC keyboard) opens a password prompt. An administrator's name and password (root or anyone in sudoers) closes the app and opens the normal desktop as that administrator, for this session only; the next start is in kiosk mode again. Wrong passwords wait 2 s, and 30 s after five. Esc, Cancel or a minute without input closes the prompt.
- **SSH** keeps working when Remote Login is on, so `ssh admin@kiosk`, then `sudo kioskctl off` and `sudo reboot`.
- **`kiosk=off` in `cmdline.txt`** on the SD card's boot partition skips kiosk mode for every start until it is taken out again. Put it at the end of the single line, separated by a space.
- **The power key** shuts down straight away in kiosk mode, as there is no dialog to answer.

## Setting up many kiosks over SSH

`kioskctl` does the same as the Settings pane; changes need root:

```
ssh admin@kiosk-07
sudo kioskctl apps                       # the apps it can start
sudo kioskctl app Browser                # by title, file name or path
sudo kioskctl args https://example.com/board "second argument"
sudo kioskctl user display
sudo kioskctl screen on                  # or: screen off 900
sudo kioskctl on
kioskctl                                 # check before restarting
sudo reboot
```

A script can loop over the hosts with the same commands. `kioskctl` with no arguments prints the state, including whether this start is running kiosk mode, was left with the key, or was skipped with `kiosk=off`.

## Boot screen

In kiosk mode the window server never draws the login window: its first frame is the Bramble logo on black, and the app's window appears only once it has drawn at full screen size (or after 10 s), so the screen goes from the boot logo straight to the app. The kernel's `crate::kiosk::active()` says whether this start is in kiosk mode, for the boot screen to skip anything it would show before the login window.

## Tested in QEMU

`make test-kiosk` runs `scripts/kiosk-test.py` on the Pi 3 with the simulated GPU compositor and again with the CPU compositor, with a test app (`scripts/kiosk`) that fills its window with one colour and logs its arguments, clicks and size:

- System Settings turns kiosk mode on with the test app (a wrong password is refused first), `kioskctl args` adds three arguments, and Restart Now restarts;
- the next start logs root in with no login window, the app gets its three arguments, and a screenshot shows the app's colour in every corner and where the menu bar and Dock would be;
- the pointer hides after 3 s and comes back on movement; a click reaches the app at screen coordinates;
- Cmd-Q, Cmd-W, Cmd-Tab, Cmd-Space, Cmd-M, Shift-Cmd-Q and Cmd-, do nothing;
- `kill -9` brings the app back; repeated crashes show the black restarting screen with the logo, the delays grow, and the app comes back when the crashes stop;
- 14 s without input leave the picture on;
- Control-Option-Command-K draws the password prompt over the app; a wrong password is refused, and with root's password the normal desktop with menu bar and Dock opens;
- with `kioskctl screen off 5` the picture goes black after 5 s and a mouse movement brings it back;
- a Wayland stand-in (`scripts/kiosk/wlkiosk.c`, a small libwayland client that logs its arguments and clicks and fills whatever size it is given with one colour), chosen with `kioskctl app` by title, starts through the bridge with its two arguments and no Terminal window, is given 1280x720 and fills the screen with no menu bar or Dock; a click reaches it at the same coordinates; `kill -9` brings it back, and `kill -9` of the bridge restarts both;
- `-append kiosk=off` (QEMU passes it to the firmware's command line) gives the normal login window, and switching kiosk mode off in System Settings works;
- the start after that shows the normal login window, and `bramble/kiosk.txt` on the card holds the settings and passes `fsck_msdos`.

## Not tested, and how to test on hardware

- **Touch screens.** Bramble has no touch driver yet; a USB touch screen that reports itself as an absolute mouse should work, since the pointer only hides and input is not blocked. To test: plug one in, start in kiosk mode, tap a button in the app and check it reacts while the pointer stays hidden.
- **`kiosk=off` from a real `cmdline.txt`.** It is read through the firmware's command line (mailbox tag 0x50001), as `gpu3d=off` is; only QEMU's `-append` was tried. To test: add ` kiosk=off` to `cmdline.txt` on a Pi 3, 4 and 5 and check the serial console says `kiosk: on, but skipped for this boot` and the login window appears.
- **The screen staying on.** Bramble never blanks the HDMI output on its own and kiosk mode adds nothing that would; displays that sleep by themselves without a changing picture were not checked. To test: leave a kiosk running a still picture overnight on each board and monitor.
- **Picture off.** With Keep the screen on turned off the picture is drawn black; the HDMI signal stays on, so a monitor may not go into standby.
- **Restart timing on slow cards.** The app is started as soon as the window server is up; a slow SD card may make the first frame take longer than in QEMU, during which the logo stays on screen.
- **Ctrl+Alt+Windows+K on PC keyboards** was tested only with QEMU's USB keyboard.
- **The Browser itself in kiosk mode.** This test uses the small Wayland stand-in, not Cog (the browser packages are about 360 MB installed). `make test-browser-display` (see [browser.md](browser.md)) starts the Browser in kiosk mode after a restart and checks that the page fills the screen; `kill -9` of `cog` in kiosk mode was not tried. To test: with the Browser in kiosk mode, `kill -9` the `cog` process and check it comes back with no address bar.
