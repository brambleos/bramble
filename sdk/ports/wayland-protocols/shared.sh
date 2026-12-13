#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp wayland-protocols "$dir/build.sh"
bramble_browser_get "wayland-protocols-$version.tar.xz" "$sha256" \
    "https://gitlab.freedesktop.org/-/project/2891/uploads/b09ec29f7a671bffbfa8896065864a04/wayland-protocols-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "wayland-protocols-$V.tar.xz" "wayland-protocols-$V"
bi_meson "$SRC/wayland-protocols-$V" -Dtests=false
bi_done "$SRC/wayland-protocols-$V/COPYING"
IN
