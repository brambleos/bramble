# Behaviour gaps against macOS Sequoia

How Bramble behaves next to macOS Sequoia, checked in the window server code and on the Pi 3 simulator. Each line says what macOS does, what Bramble does, the fix size (S under an hour, M a few hours, L a day or more) and the owner. Owners: window server (system/windowserver and the kernel input path), controls (sdk/crates/bramble-gui and bramble-draw), Settings, Files, apps.

Ticked items were fixed in this pass.

## Keyboard

- [x] ⌘Tab: macOS switches to the most recently used other app and brings all its windows forward; ⌘⇧Tab goes the other way. Bramble raised the bottom window of any app. Now switches apps in most-recent order. S, window server.
- [ ] ⌘Tab switcher panel: macOS shows a row of app icons while ⌘ is held and switches on release. Bramble has no panel; quick ⌘Tab taps behave like macOS, holding ⌘ and pressing Tab again steps further back without a panel. M, window server (needs a modifier-release record from the kernel input path).
- [x] ⌘`: macOS cycles the windows of the frontmost app only. Bramble cycled every window. S, window server.
- [x] ⌘H hides the frontmost app, ⌥⌘H hides the others. Bramble had neither. S, window server.
- [x] ⌘N on the desktop opens a new Files window (Finder's ⌘N); ⌘⇧N on the desktop makes a new folder. Bramble opened a Terminal and had no ⌘⇧N. S, window server.
- [x] ⌘Q, ⌘W, ⌘M, ⌘, and ⌘Space already match.
- [x] ⌃⌘Q locks the screen: the login screen shows only the signed-in user and the password unlocks the same session with its windows. Bramble had no lock; a new kernel login call (L_UNLOCK) checks the signed-in user's own password without starting a second session. S, window server and src/winserver.
- [x] ⌘⇧3 saves the whole screen; ⌘⇧4 drags a selection with a crosshair and a size read-out, Space switches to picking a window (highlighted under the pointer, saved with its shadow on a transparent background, or without it when ⌥ is held on the click), Escape cancels; ⌘⇧5 shows a screenshot toolbar (close, whole screen, window, selection, Options with Save to Desktop, Documents or Clipboard, Capture). Files are named "Screenshot YYYY-MM-DD at HH.MM.SS.png", written as PNG on a separate thread from the window server's own composited frame, with a shutter sound unless sound is muted and a floating thumbnail at the bottom right for 5 s (click opens it in Preview, drag right dismisses it). Bramble had none of this (⌘⇧3 reached apps as ⌘3). M, window server and kernel input.
- [ ] Adding ⌃ copies to the clipboard: Bramble's clipboard holds text only, so the image is kept in ~/.Clipboard/Screenshot.png and nothing can paste it yet. M, kernel relay (a typed clipboard), controls (bramble-gui clipboard calls) and apps (paste images in Preview, Notes and TextEdit).
- [ ] Screenshots: the camera pointer in window mode, the timer and "Show Floating Thumbnail" and "Remember Last Selection" options, saving only after the thumbnail leaves, dragging the thumbnail into a window, and screen recording. S to L, window server.
- [x] ⌥⌘⎋ opens Force Quit Applications. A centred panel lists the signed-in user's own apps (system services excluded); arrow/letter-key selection, Return confirms a "Force NAME to quit? You will lose unsaved changes." sheet, a second Return kills the process (a hung app that never reads its events is ended too), Escape cancels. The shortcut does nothing at the login screen, while locked, or in kiosk mode, and works on the desktop. M, window server.
- [ ] Fn and media keys: Mute, Volume Up and Volume Down work. Brightness, play/pause and Mission Control keys do nothing. M, kernel input and window server.
- [x] ⌃F2 moves keyboard focus to the menu bar and opens the first menu; it does nothing at the login screen, while locked, or in kiosk mode, and works on the desktop. S, window server.
- [x] Spotlight and Launchpad search fields: ⌥⌫ deletes a word, ⌘⌫ clears the field, Escape clears the text before it closes Spotlight. Bramble closed Spotlight on ⌘⌫ and Escape. S, window server.
- [ ] Text fields in apps: ⌥←/→ by word, ⌘←/→ to line ends, ⌘↑/↓ to the ends, ⇧ to extend, ⌥⌫ and ⌘⌫. The window server delivers all of these with their modifiers, but there is no shared text field: each app handles its own keys and most handle only ← → and ⌫ (for example the Files Connect to Server fields ignore ← and →). M, controls (a shared editable text field in bramble-gui), then apps.
- [x] Terminal: ⌥←/→ by word and ⌥⌫ already work.
- [ ] Terminal: ⌘← and ⌘→ (line start and end) and ⌘⌫ (delete to line start) do nothing. S, apps.

## Menu bar

- [x] App menu: About, Settings… ⌘, Hide ⌘H, Hide Others ⌥⌘H, Show All, Quit ⌘Q. Bramble had only About and Quit. S, window server.
- [x] Bramble menu: Lock Screen ⌃⌘Q now sits above Log Out, as in macOS. S, window server.
- [ ] Bramble menu: Activity Monitor and Disk Utility sit where macOS has App Store…; kept. S, window server.
- [ ] Bramble menu: Sleep and Recent Items (Force Quit… is there). M, window server (sleep needs a display-off state in the kernel).
- [x] Window menu: Minimise, Zoom, Fill, Centre, Move to the Left or Right Half, Return to Previous Size, then Bring All to Front and the window list. Bramble had Minimise, Zoom and tab items only. S, window server.
- [ ] Edit menu: macOS apps always have Undo, Redo, Cut, Copy, Paste, Select All, Emoji & Symbols. Bramble shows an Edit menu only when the app sends one. M, controls (a standard Edit menu from bramble-gui) and apps.
- [x] Menu keyboard navigation: ↑ ↓ Return and Escape worked; ← and → now move to the neighbouring menu. S, window server.
- [ ] Typing a letter in an open menu to jump to an item. S, window server.
- [x] A click on a menu title opens the menu and leaves it open; a press-drag-release picks an item. Already matches.
- [ ] Submenus (such as Window > Move & Resize). Menus are flat, so the tiling items are listed directly. M, window server.

## Windows

- [x] Click to focus and raise, inactive windows with grey traffic lights and a lighter shadow. Already matches.
- [x] Resize cursors on all four edges and corners. Already match.
- [ ] Double-click a title bar follows Desktop & Dock > "Double-click a window's title bar to" (Zoom, Minimise or nothing). Bramble always zooms. S, Settings and the kernel prefs file (src/prefs.rs) for the new setting; the window server then needs a few lines.
- [x] Dragging from an app's unified toolbar band moves the window, double-click zooms. Already matches (WIN_STYLE FULL).
- [x] Green button zooms to fill the visible area and back. macOS Sequoia's green button enters full screen, with tiling choices on hover; Bramble zooms (the older behaviour, also on ⌥-click in macOS). Kept: there is no full-screen space.
- [ ] Green-button hover menu with Fill, Centre and halves. M, window server.
- [x] Minimise into the Dock with the genie and restore from the Dock or the Window menu. Already matches.
- [ ] Minimised windows as their own tiles on the right of the Dock, before the Bin. Bramble animates into the app's icon and lists minimised windows in the app's Dock menu. M, window server (Dock layout).
- [x] Window tiling by dragging to a screen edge (Sequoia): drag to the left or right edge to fill that half, to the top edge to fill the screen, with an outline preview; dragging a tiled window off restores its earlier size. Bramble had none. M, window server.
- [x] Remembering window positions per app: when an app has no window open, its next window opens where its last one closed (at the size the app asks for), during the session. Bramble cascaded every window from the centre. S, window server.
- [ ] Remembering positions across restarts. S, window server (needs a saved file or a prefs key).
- [ ] Clicking a background window's content: macOS raises it and, for most apps, does not pass the click on. Bramble raises and passes the click on. Kept: Bramble's apps rely on it.

## Dock

- [x] Bounce on launch (three bounces), running indicators (with the Desktop & Dock setting), magnification. Already match.
- [x] Clicking a running app brings all of its windows forward and, when all are minimised, restores one. Bramble raised only the app's first window. S, window server.
- [x] Right-click menus: window list, Show All Windows, Hide, Quit, Force Quit, Keep in Dock, Remove from Dock; Show in Files for items. Already match.
- [x] Hide in a Dock menu now hides the app (it used to minimise every window into the Dock) and turns into Show while the app is hidden. S, window server.
- [x] Drag an item off the Dock to remove it, with a puff. Already matches.
- [ ] Options submenu (Keep in Dock, Open at Login, Show in Files) for apps. Flat in Bramble. S, window server.

## Launchpad and Spotlight

- [x] Launchpad: F4 or the Dock opens it, typing searches, arrow keys and Return pick, Escape clears then closes, page keys turn pages. Already matches.
- [x] Spotlight: ⌘Space toggles it, typing searches, ↑ ↓ Tab and Return pick. Already matches; Escape now clears the text first.

## Files

The window server only handles the desktop icons; the rest belongs to Files.

- [x] ⌘⌫ moves to the Bin, ⌘⇧⌫ empties the Bin, space bar Quick Look, ⌘I Get Info. Already match (seen in the GUI test).
- [x] Desktop icons: ⌘O and ⌘↓ open, ⌘⌫ moves to the Bin. Already match.
- [x] ⌘O, ⌘⇧N and Return to rename inside Files windows: checked by `make test-wyse-fileskeys`. Return marks the name without its extension, ⌘A the whole name, End goes behind the extension; other shortcuts end the rename first and keep the name. Files.
- [x] Return on a selected desktop icon renames it in place: Tab cycles the desktop icons, Return selects the name without its extension (the extension is kept), Return commits, Escape gives up; an empty name, a name with "/", and a name that already exists are refused. S, window server.

## Cursors and sounds

- [x] Arrow and resize cursors. Already match.
- [ ] I-beam over text, pointing hand over links, busy cursor for an app that stops answering. Needs new cursor art (controls, bramble-draw) and a message for apps to ask for a cursor (window server and controls). M.
- [x] Alert sound: the chosen alert sound now plays when a shortcut does nothing on the desktop and when a click lands outside an open alert. S, window server.
- [ ] Empty Bin sound. S, window server (needs a new synth sound in the kernel).

## Animations

Durations measured against macOS Sequoia at normal speed.

- [x] Minimise genie: macOS about 0.5 s; Bramble 0.46 s. Matches.
- [x] Restore from the Dock: macOS about 0.4 s; Bramble 0.38 s. Matches.
- [x] Zoom: macOS about 0.25 s; Bramble 0.26 s. Matches.
- [ ] Window open (scale up from 0.95 with a fade, about 0.2 s) and close (fade, about 0.15 s): Bramble shows and removes windows at once. M, window server (a cached-snapshot animation like the zoom one).
- [ ] Sheets sliding from under the title bar (about 0.25 s): Bramble has no sheets; dialogs are separate windows. L, controls and window server.
- [ ] Alerts: macOS alerts appear with a short scale-in. Bramble's alerts appear at once. S, window server.
