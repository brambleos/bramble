# Work by others in this repository

Bramble is released under the MIT licence (see `LICENSE`). The files below belong to other people and keep their own
licences; the MIT licence of this repository does not cover them.

| Files | Owner and source | Licence |
|---|---|---|
| `boot/firmware/brcmfmac*`, `boot/firmware/*.hcd` | Cypress Semiconductor: Wi-Fi and Bluetooth firmware for the Raspberry Pi, unchanged, binary only | `boot/firmware/LICENCE.cypress`: may be passed on in binary form, for use with Cypress chips only |
| `assets/fonts/ui-*` | subsets of Inter | SIL Open Font License 1.1, `assets/fonts/Inter-OFL.txt` |
| `assets/fonts/jetbrains-*` | subsets of JetBrains Mono | SIL Open Font License 1.1, `assets/fonts/JetBrainsMono-OFL.txt` |
| `assets/fonts/fira-*` | subsets of Fira Mono | SIL Open Font License 1.1, `assets/fonts/FiraMono-OFL.txt` |
| `assets/fonts/courier-*` | subsets of Courier Prime | SIL Open Font License 1.1, `assets/fonts/CourierPrime-OFL.txt` |
| `assets/fonts/mono-*` | subsets of DejaVu Sans Mono | `assets/fonts/DejaVu-LICENSE.txt` |
| `src/v3d/validate.rs` | a Rust port of Mesa's `src/gallium/drivers/vc4/kernel`, Copyright 2014-2015 Broadcom | MIT, in the file |
| `sdk/ports/sdl2/SDL_waylandframebuffer.*` | SDL, Copyright Sam Lantinga | zlib, in the files |
| `sdk/ports/*/*.patch` | changes to the program each folder is named after | the licence of that program |
| `sdk/ports/*/LICENSE*`, `sdk/ports/*/COPYING*` | licence texts of the programs the ports build | their own |

The build scripts in `sdk/ports` and `sdk/debian` download programs such as GCC, git, VLC and PostgreSQL from their own
projects. None of their source is in this repository. What they build keeps the licence of its project, several of them
GPL or LGPL; `sdk/package-info.txt` lists the licence of each package. `make sdcard` also downloads the Raspberry Pi boot
firmware, which has a licence of its own (`LICENCE.broadcom`, copied to the card beside it).

The documents a driver was written from are named in its source or in `docs/`.

Raspberry Pi is a trademark of Raspberry Pi Ltd, Dell and Wyse are trademarks of Dell Inc., and Mac and macOS are
trademarks of Apple Inc. Bramble is not affiliated with any of them.
