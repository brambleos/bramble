# Packages for two machines

The Wyse 5070 runs x86_64 and the Pis run aarch64. This says how one repository folder serves
both, what changed for each reader and writer of the repository, and what the tests check.

The layout is a folder with a repository at the root, exactly the layout and the exact lines
every published list has always had, and a second repository in the `x86_64/` folder of the
same folder, signed with the same key:

```
URL/                      URL/x86_64/
  index                   index                bramble-repo-x86_64 1
  index.sig               index.sig            (same key, same serial)
  pool/NAME-VERSION.app   pool/NAME-VERSION.app
  pool/index-large        pool/index-large     bramble-repo-large-x86_64 1
  meta                    meta                 bramble-meta-x86_64 1
```

The lines in both lists are the six fields they have always had, and both pool names are the
`pool/NAME-VERSION.app` they have always been, because each list is one machine's and needs no
machine in it. The two halves are told apart by the lines that start them: the aarch64 lists
start `bramble-repo 1`, `bramble-repo-large 1`, `bramble-meta 1`; the x86_64 ones start
`bramble-repo-x86_64 1`, `bramble-repo-large-x86_64 1`, `bramble-meta-x86_64 1`. A list that
does not start with the line of the machine it is served to is refused before anything else in
it is read, and a package packed for the other machine is refused when it is pointed at for an
install, the message naming both machines.

## What names the machine in a package

The machine lives in the package manifest, in `arch`, and only x86_64 packages carry the line:
`pack` writes `arch = x86_64` when it packs for that machine (refusing any other program) and
writes nothing for the aarch64 ones, where the key is absent. That is the value every manifest
has always had, so a package built before this change is what it always was. The kernel's
`arch` rule (`src/app.rs`) accepts only the two names and treats an absent key as aarch64, the
way it treats an absent `group`. The Packages app reads the same manifests, so it inherits the
rule without any change of its own, and a kernel that could not read a package should not
describe it.

## The reader: `pkg` in the kernel

The kernel learns the folder in one place: `base()` in `src/shell/pkg.rs` builds the
repository's address from the saved URL, and on a kernel built for x86_64 it appends the
`x86_64/` folder before any file is fetched. Everything after that — the index, the large
index, the pool, the meta — comes out of the one address, so a repository saved for one
machine is used exactly as it has always been, and the aarch64 kernel builds the address it
has always built. The expected list lines are the one place that differ per kernel, held in
`FORMAT` and the large index's line, so the x86_64 kernel expects its own and the aarch64
one expects what it has always expected. `pkg info` shows the machine beside the size, and
the same check runs when a package file is pointed at by hand: `pkg install NAME-VERSION.app`
reads the file, reads the machine out of its manifest, and refuses it there when it is not
this one, naming both. That is also the only refusal a package ever meets: a package reads
and runs without a machine check, and the card's boot-time preinstall path
(`scripts/preinstall.py`) takes the same folder split, descending into `x86_64/` for the
Wyse image and checking each list against the lines of the machine it is building for, so an
x86_64 card image gets its x86_64 packages and a Pi image its aarch64 ones from the one
address.

## The writer: `pkgrepo.py`

`build RECIPES REPO KEYFILE` signs the aarch64 repository at the root of the folder, exactly
as before, and `build RECIPES REPO KEYFILE --arch x86_64` signs the one in the `x86_64/`
folder of it: the package files are copied into `x86_64/pool/`, the lists written with the
x86_64 lines, and the large index and the meta get their own x86_64 lines too. The machine of
each recipe is read out of the package file, not the recipe, so a recipe cannot claim a
machine the package does not name; a package that names the other machine is refused at build
time. One key signs both halves, and the lines are what keep them apart.

## The build

Everything that builds packages already takes the architecture from the board:
`PACK_ARCH_wyse := x86_64` (Makefile:46) makes `pack` refuse any program that is not
x86_64, and the per-arch build folders (`APPS_DIR`, `CARD_APPS_DIR`, `PORTS_WORK`, …) move
under `build/x86_64/` when the board is not aarch64, so an x86_64 build cannot overwrite an
aarch64 tree. `scripts/x86-catalog.py` builds the x86_64 half of a local catalogue from the
x86_64 build outputs: it scans `build/x86_64/` and the ports' pool, writes a recipes file,
signs it with a local key into `build/x86-catalog/repo` and prints the index, so a Wyse can
point `pkg repo` at it; the aarch64 packages with no x86_64 build yet are listed at the end
with the reason, so the catalogue's gaps stay visible in one place.

## The tests

`make test-archrepo` (BOARD=virt) is the check for the aarch64 side of a folder that holds
both: it packs `hello`, `bench` and `abi` for each machine, plus one `pack --kind files`
package holding a marker that names the machine it was built for, publishes both halves under
a throwaway key, and boots a Pi against the served folder. The Pi sees the three aarch64
packages and only them, `pkg search` and `pkg info` show the machine, `pkg verify` proves
the aarch64 bytes arrived, the marker inside the tree package names aarch64, a package of
the other machine pulled by hand out of its folder is refused naming both, and a build that
mixes a package in the wrong half is refused on the host.

`make test-archrepo-wyse` (BOARD=wyse) is the mirror, seen from a Wyse stick booted in QEMU
with a user-mode NIC at the same folder: the stick reads the `x86_64/` repository, sees and
installs only its half, refuses a package of the other machine pointed at by hand, and then
the aarch64 index and signature are copied onto the `x86_64/index` address — the signature
is good, the key is shared, so the only thing that can refuse it is the line that starts it
— and a run with the correct list restored shows the machine is not wedged by the refusal.
