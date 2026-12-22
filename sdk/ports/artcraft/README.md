# The ArtCraft suite

Office and picture programs written in Rust with egui, from https://github.com/storytold
(MIT or Apache-2.0): WordCraft (.docx), GridCraft (.xlsx), DeckCraft (.pptx), PhotoCraft, PdfCraft and
VectorCraft (.svg, .ai).

    PORT_ARCH=x86_64 sh sdk/ports/artcraft/build.sh build/x86_64/ports none target/.../pack OUT [APP...]

Every source is fetched as one exact commit; `build.sh` lists them. Each program gives two packages:

| package | what is in it |
| --- | --- |
| `wordcraft-app` | the program the Launchpad starts: icon, title, permissions, file types, 10 KB of code |
| `wordcraft` | `/usr/lib/artcraft/libwordcraft.so`, the program itself, and the licence texts |

`pkg install wordcraft` brings both. The programs ask for no network permission, and their update
checks are off: new versions come with `pkg upgrade`.

## How they draw

The programs know egui and nothing of the system under it. `eframe/hook.py` puts one more backend
into their version of eframe, `eframe/bramble.rs`, which uses `sdk/crates/bramble-egui`: windows
through bramble-gui, and egui's triangles drawn on the processor straight into the window's shared
memory. The Dell has no graphics driver, so there is nothing faster to hand them to.

- The program sleeps in the kernel until there is input or egui asks for a frame. A window that shows
  nothing new costs nothing.
- The shapes of a frame are compared with the last ones, and only the areas that differ are drawn, in
  tiles, on up to three more threads. When a program replaces a picture with one of the same size, as
  WordCraft does with the page for each letter, only the part of it that differs counts as changed.
- Nothing moves by itself: `still()` in `eframe/bramble.rs` turns the animations of the programs off, and
  with them the blinking of the text cursor, which cost 11 to 18 % of a core for as long as a field
  had the focus.
- `rfd` and `arboard` stand in for the crates of those names: Bramble's file dialogs and clipboard.
  The clipboard of the desktop holds text; formatting and pictures stay inside the program that
  copied them.
- Programs ask once a frame what was pressed, and a frame can take longer here than a key or a double
  click. `view.rs` therefore hands over only as much input as a program can tell apart: a click and
  its release, a stroke and its end, and letters typed after a click come in frames of their own.
- The programs offer file dialogs only where they find the program `zenity`. The packages carry a script of
  that name which only answers "cancelled"; it is never run, because Bramble's `rfd` shows the dialog.

## Why a library and a small program

The kernel reads the program of a package whole, checks its sum and copies it to memory on core 0
before the first instruction. For a 9 MB program that took 229 to 255 ms, in which the desktop stood
still; these are over 100 MB. A library is mapped by the dynamic linker instead, and a page of it is
read when it is touched, on the core that touches it. The same 9 MB program then held core 0 for 38 ms
at the most, WordCraft for 9 ms.

rustc makes code for a shared library only from library crates, so the patches turn each program into
a library with a one-line program, and `link/ld.lld` links that as a library with one symbol, `main`.
Link time optimisation has to stay off: it makes thread-local accesses that only a program may have.

PhotoCraft holds so much code that at the usual optimisation it is 268 MB, over the 256 MB a package may
have. `profile_of` in `build.sh` builds it and VectorCraft for size, and the crates that work on pixels
for speed.

## What the patches change

`patches/NAME.patch`, besides the split above: update checks off; Bramble's title bar in place of the
program's own; the desktop's clipboard; mimalloc, because musl gives the memory of each large picture
back to the kernel and takes it again page by page. Animations that would keep a processor busy for
nothing: WordCraft's caret does not fade and stops blinking after ten seconds, its start page no longer
draws itself once a second, and GridCraft's outline around copied cells stands still. DeckCraft plays
sound through Bramble's sound calls in place of ALSA.

A new version: put its commit and the egui commit from its Cargo.toml into `build.sh`, apply the old
patch with `git apply --3way`, let `cargo fetch` bring Cargo.lock up to date, and write the patch again
with `git diff`, the path of the sdk folder replaced by `@SDK@`.

To see what frames cost, create `~/.bramble-egui-stats` in Bramble; each frame adds a line to it.
