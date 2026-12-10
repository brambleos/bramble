# Visual pass against macOS Sequoia

Baseline and after screenshots were taken at 1920x1080 and 1280x720, light and dark, on the Pi 3 simulator (`GPU=sim`). All art is original; nothing was taken from Apple.

Reference metrics used (points, scaled by `M`): title bar 28, unified toolbar band 52, window radius 10, traffic lights 12 across on 20 centres at (14, 14) in a title bar and (26, 26) in a unified band, menu rows 22 with a 5 inset and radius 7, sidebar rows 28 with a 6 radius pill, push buttons 22 high, switches 32x19, slider knob about 20, focus ring accent at about half alpha, 3 wide, group headings 13 bold.

## Shared layer

- [x] Window shadow: one soft blur replaced by a diffuse key shadow plus a tight ambient one, both cached in the 9-slice mask (no per-frame blur).
- [x] Traffic lights: Sequoia colours, darker rims, grey inactive lights in both modes, hover glyph inks matched to each light.
- [x] Title bar separator lighter in light mode and darker in dark mode; dark windows get a faint inner top highlight.
- [x] Unified toolbars: new `WIN_STYLE` flags. `SEAMLESS` paints the title bar from the app's first row and drops the separator; `NO_TITLE` hides the title text; `FULL` gives the app the whole frame, with the lights at (26, 26) in a 52 band and `begin_move`/`zoom` for empty band clicks. Logged test positions stay in title-bar-relative coordinates. A resize sent to an app while it is in its own system call is now held and delivered after the step instead of being dropped, so a `FULL` window gets its full height.
- [x] Push buttons: 5.5 radius, drop shadow, gradient default button, pressed and disabled states, dark top highlight (`ui::button_state`, `ui::bezel`).
- [x] Switches 32x19 with a soft knob shadow; off track is a neutral fill, not a grey control colour.
- [x] Sliders: larger 19 pt knob with an edge, grey knob in dark mode.
- [x] Segmented controls: neutral track, raised white (light) or grey (dark) selected segment, separators between unselected segments, 13 pt labels when they fit.
- [x] New shared widgets: pop-up button with the accent double-chevron cap, inline pop-up, text field with focus ring, search field with magnifier and clear button, stepper, focus ring, sidebar header and pill.
- [x] Grouped forms: 13 pt bold headings, 8 radius cards, 36 pt rows.
- [x] `M::toolbar_h` (52) and theme helpers for accent hover, pressed and ring colours.
- [x] Menus: faint inner highlight edge in dark mode.
- [x] Control Centre: grouped modules (tall connectivity module on the left, stacked tiles on the right), 16 radius panel, module cards with soft shadows, 28 pt icon discs that take the accent when on.
- [x] Spotlight: real app, folder, file and settings icons in results instead of generic glyph tiles; results grouped under kind headings; 30 pt rows; dark inner edge.
- [x] bramble-gui apps follow the appearance: `ui::sync_appearance()`, `ui::dark()`, `ui::accent()` and `ui::theme()` read `/proc/bramble/desktop`.
- [ ] Vibrancy on sidebars and menus is still a flat tint; a cached blur behind moving windows would cost too much on a Pi 3.
- [ ] No SF-like optical sizing: the system font has one design, so 11 pt and 13 pt text share spacing.
- [ ] Scroll bars are still always drawn the same width; no overlay scroll bars that fade.

## Desktop

- [x] Control Centre and Spotlight as above.
- [ ] Menu bar, Dock and Launchpad were already close (frosted wallpaper, magnification, folder pages); left as they were.
- [ ] Alerts keep their existing layout (icon on top, stacked buttons); already Sequoia-like.

## Apps

- [x] System Settings: unified full-height window, sidebar runs under the lights, search field at the top of the sidebar that filters panes, back and forward buttons with history, pane title in the 52 band, separator only when the pane scrolls, 206 pt sidebar.
- [x] Files (and Disk Utility): unified full-height window; the toolbar is the title bar; 15 pt bold title; the band drags and double-click zooms.
- [x] Activity Monitor: seamless title bar, dark mode, Sequoia-style segmented tabs (raised segment, not an accent fill), borderless stop button.
- [x] Calculator: seamless dark title bar without a title.
- [x] About, Calendar and Notes: seamless, no title text (the apps draw their own headings).
- [x] Console, Mines, Preview, Sketch: seamless title bars.
- [x] Notes, Preview and Sketch: dark mode (the canvas and pages stay white).
- [ ] Terminal: the default scheme stays light in dark mode; the GUI test expects a white terminal at the default scheme.
- [ ] System Information keeps a plain title bar.
- [ ] TextEdit untouched (being rewritten elsewhere).
- [ ] Get Info and Quick Look windows keep their layouts.
