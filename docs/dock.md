# Adding to the Dock, and Launchpad folders

## Dock

Drag onto the Dock to keep something there:

- an app from the Launchpad, or an `.app` from Files or the desktop, goes among the apps, left of the divider;
- a folder, a drive or a document from Files or the desktop goes right of the divider, before the Bin.

While you drag over the Dock the icons slide apart to open a gap under the pointer, and the gap follows the pointer. Drop and the icon flies into the gap; drop anywhere else and the icons close up again. A document held over an app opens with that app, over a folder in the Dock goes into that folder, and over the Bin goes to the Bin, as before.

Drag a Dock icon along the Dock to move it. Drag it up off the Dock and hold: after about half a second "Remove" shows above it, and letting go removes it with a puff. An app that is running cannot be removed while it runs: it flies back to its place. Files, Launchpad and the Bin always stay. Right-click a Dock icon for Keep in Dock (ticked when kept; choose it again to stop keeping a running app) and Remove from Dock (for kept items that are not running). Folders and documents in the Dock have Open, Show in Files and Remove from Dock. Clicking a folder opens it in Files, a document opens in its app, and an app without a window opens in Terminal.

The Dock is kept in `bramble/settings.txt`, so it comes back after the window server restarts and after a restart:

```
dock order = Files,Launchpad,Terminal,Calculator,Calendar,Activity Monitor,System Settings,TextEdit,Preview
dock keep = Calculator
dock items = /root/Desktop/mines.app,/root/Desktop/projects,/root/Desktop/notes.txt
```

`dock keep` lists installed apps by name, `dock items` lists other apps and the folders and documents by path (up to 32, no commas), and `dock hidden` lists built-in Dock apps you removed. Items whose path is gone are left out of the Dock but stay in the file.

The window server logs each step on the serial console: `desktop: dock gap at place N`, `desktop: added NAME to the Dock at place N`, `desktop: moved NAME to place N in the Dock`, `desktop: removed NAME from the Dock`, `desktop: NAME settled into the Dock in N frames`, `desktop: removal puff in N frames`, `desktop: dock has A|B|…|Bin` and, after each animation, `desktop: dock animation N frames, frame time median X ms, worst Y ms`.

The slide, fly and puff run in the window server's frame loop. The Dock stays on its own display-engine plane; while icons slide only that plane is redrawn, and the flying or vanishing icon is drawn on the drag plane (the same one that carries a dragged file), so nothing under them is recomposed.

## Launchpad folders

An open folder blurs and darkens everything behind it, and its panel, title and icons stay sharp on top. The panel grows out of the folder's icon while the blur fades in (0.28 s) and shrinks back into it when the folder closes (0.22 s): with Esc, or a click outside the panel.

The blur is made once, when the folder opens: the Launchpad page is shrunk to a quarter in each direction, box-blurred three times and darkened, and kept. Each frame of the animation then only mixes the sharp page with that kept picture and scales the panel, which costs about as much as a plain Launchpad frame. The log line `launchpad: folder opened in N frames, frame time median X ms, worst Y ms, backdrop blurred in Z ms` gives the cost on the board it runs on.

## Opening and closing the Launchpad

The Launchpad opens with an animation: the desktop fades into the frosted, darkened wallpaper while the grid of apps fades in, starting at 1.1 times its size and settling to full size (0.25 s, easing out). Closing is the reverse (0.2 s): the grid fades out while growing slightly and the desktop comes back. That happens with Esc, a click on empty space or on the Launchpad icon, and when an app is chosen; the chosen app starts at once, so its window opens while the grid fades. The Launchpad icon does not bounce, and the Dock's magnification waits until the animation has finished.

The apps are ready before the Launchpad is asked for. After login a thread in the window server lists `/System/Applications`, `/Applications`, `/Packages` and `~/Applications`, reads each package's manifest and makes the icons, and keeps them with each file's size, modification time and inode. It watches those folders with inotify: when an `.app` is added, replaced or removed it lists them again and makes icons only for the files that changed, so installing one app makes one icon. It then lays out a Launchpad page off screen. Opening the Launchpad takes that page, so nothing is read from the card and no icon is drawn when it opens. The darkened backdrop is made once per wallpaper, the desktop under the Launchpad is copied once when it opens, and each frame of the animation only mixes the two and scales the page of icons. The CPU does the mixing and scaling: the kernel sets up each display engine plane to show its buffer at its own size and at full strength, so the planes cannot fade or scale the page. While the Launchpad animates, each frame is due 1/60 s after the previous one started rather than after it finished, so the time spent drawing does not halve the frame rate.

The window server logs `launchpad: prepared N apps in X ms (K icons made, H hidden)` each time it prepares the apps, `launchpad: first frame X ms after the toggle (set up in Y ms, frame Z ms)` each time the Launchpad opens (`first closing frame` when it closes), and `launchpad: opened in N frames, frame time median X ms, worst Y ms` (or `closed in`) after each animation.

## Tests

`make test-dock` boots the Pi 3B build twice in QEMU, once with the simulated display engine (`GPU=sim`, every plane checked against the CPU compositor and watched for changes while on screen) and once on the CPU compositor. On a fresh SD card image it drags an app from the Launchpad onto the Dock and checks from a screenshot taken mid-drag that the icons on both sides moved apart by half an icon, drops it and checks the new icon is drawn; moves it along the Dock; drags a folder, a document and an `.app` from the desktop to the right places; drags the new app off and checks the Remove label and the puff; drags running Terminal off and checks it springs back; kills the window server and checks the Dock comes back the same; opens a Launchpad folder and checks from screenshots that the backdrop is darker and blurred (sharp edges fall to under a fifth) while the panel stays sharp; closes it with Esc and with a click outside; then shuts down, reads `settings.txt` off the card and boots again to check the Dock once more. It prints the frame costs it saw.

`make test-launchpad` boots the Pi 3B build twice in QEMU the same way, with the packages from `make preinstall` on the card when they have been fetched. It waits for the apps to be prepared after login, opens the Launchpad from the Dock five times, and closes it with Esc, with a click on empty space and by typing calc and Enter (Calculator opens). It installs a test app from a repository on the host with `pkg install` and checks that the Launchpad was prepared again in the background and shows the app with its own icon, then removes it and checks it is gone. It fails if an open or a close takes more than 150 ms to its first frame (`LAUNCHPAD_FIRST_MS`), if an animation has fewer than 3 frames, or if an animation's median frame time is over 45 ms (`LAUNCHPAD_FRAME_MS`). With `LAUNCHPAD_MEASURE=1` it only prints the timings.

## On the Pi

Not tested on hardware. On a Pi 5 (and a Pi 3B) with a screen:

1. Open the Launchpad, drag an app slowly over the Dock: the icons should slide apart and follow the pointer, without the Dock flickering or jumping. Drop it: it should glide into the gap. `dmesg | grep 'dock animation'` gives the frame times.
2. Drag a folder from the desktop or Files to the right of the divider, then drag the new app up off the Dock and hold until "Remove" shows; let go.
3. `sudo launchctl kill KILL system/com.bramble.windowserver`, then Restart: the Dock should come back the same both times.
4. Open and close the Launchpad a few times from the Dock and with Esc: the grid should fade and settle in at once, every time, also right after login and after `pkg install` of an app. `dmesg | grep launchpad:` gives the time to the first frame and the frame times.
5. Open the Utilities folder in the Launchpad: everything behind it should be blurred and dark. `dmesg | grep 'launchpad: folder'` gives the open and close frame times and the time to blur the backdrop; at 1080p the blur should take a few tens of milliseconds on the Pi 5 and the frames should stay near the plain Launchpad's.
