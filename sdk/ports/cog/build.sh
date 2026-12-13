#!/bin/sh
set -eu
version=0.18.5
sha256=0ede9d09ab635ac519beec0543378e3fc51b56561a5fb7aa9c0cbca54c31b97c
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp cog "$dir/bramble.patch"
bramble_browser_get "cog-$version.tar.xz" "$sha256" "https://wpewebkit.org/releases/cog-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "cog-$V.tar.xz" "cog-$V"
bi_patch bramble.patch
bi_meson "$SRC/cog-$V" -Dplatforms= -Dwpe_api=2.0 -Dprograms=true -Dlibmanette=disabled -Ddocumentation=false \
    -Dmanpages=false -Dcog_home_uri=about:blank -Dc_link_args=-Wl,-rpath,/usr/lib/cog
rm -f "$ST/usr/bin/cogctl"
rm -rf "$ST/usr/include" "$ST/usr/lib/pkgconfig" "$ST/usr/share/dbus-1"
strip --strip-unneeded "$ST/usr/bin/cog" "$ST"/usr/lib/libcogcore.so.* 2>> "$L"
bi_done "$SRC/cog-$V/COPYING"
IN
