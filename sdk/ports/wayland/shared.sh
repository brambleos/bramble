#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp wayland "$dir/build.sh"
bramble_browser_get "wayland-$version.tar.xz" "$sha256" \
    "https://gitlab.freedesktop.org/-/project/121/uploads/5f5d2e19a230e8b8250d9a7c2f280846/wayland-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "wayland-$V.tar.xz" "wayland-$V"
bi_meson "$SRC/wayland-$V" -Dscanner=true -Dtests=false -Ddocumentation=false -Ddtd_validation=false
bi_done "$SRC/wayland-$V/COPYING"
IN
