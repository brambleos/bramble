#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
root=$work/root
scanner=$work/wayland-host/bin/wayland-scanner
[ -f "$root/usr/lib/pkgconfig/sdl2.pc" ] && [ -x "$scanner" ] || { echo "!! build the Wayland ports first with make wayland-libs" >&2; exit 1; }
sdl=$(ls -d "$work"/SDL2-*/test | tail -1)
gen=$work/wayland-clients
rm -rf "$gen"
mkdir -p "$gen" "$out"
protocols=$root/usr/share/wayland-protocols
for p in stable/xdg-shell/xdg-shell unstable/xdg-decoration/xdg-decoration-unstable-v1; do
    name=${p##*/}
    "$scanner" client-header "$protocols/$p.xml" "$gen/$name-client-protocol.h"
    "$scanner" private-code "$protocols/$p.xml" "$gen/$name-protocol.c"
done
cd "$gen"
eval "$(bramble_tool)"
PKG_CONFIG_SYSROOT_DIR=$root
PKG_CONFIG_LIBDIR=$root/usr/lib/pkgconfig
PKG_CONFIG_PATH=
export PKG_CONFIG_SYSROOT_DIR PKG_CONFIG_LIBDIR PKG_CONFIG_PATH
$CC -O2 -Wall -I"$gen" $(pkg-config --cflags wayland-client xkbcommon) "$dir/clients/wlhello.c" xdg-shell-protocol.c xdg-decoration-unstable-v1-protocol.c -o wlhello $(pkg-config --static --libs wayland-client xkbcommon)
"$pack" wlhello "$out/wlhello.app" --name wlhello --version 1.0.0 --title "Wayland hello" --launchpad no --stack 1M > /dev/null
for t in testdraw2 testsprite2; do
    $CC -O2 $(pkg-config --cflags sdl2) "$sdl/$t.c" "$sdl/testutils.c" -o "$t" -lSDL2_test $(pkg-config --static --libs sdl2)
    "$pack" "$t" "$out/$t.app" --name "$t" --version 2.32.10 --launchpad no --stack 1M > /dev/null
done
cp "$sdl/icon.bmp" "$out/icon.bmp"
echo "built wlhello, testdraw2 and testsprite2 into $out"
