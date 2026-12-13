#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp libxkbcommon "$dir/build.sh" "$dir/xkb/rules/evdev"
bramble_browser_get "libxkbcommon-$version.tar.gz" "$sha256" "https://github.com/xkbcommon/libxkbcommon/archive/refs/tags/xkbcommon-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk meson bison
bi_unpack "libxkbcommon-$V.tar.gz" "libxkbcommon-xkbcommon-$V"
bi_meson "$SRC/libxkbcommon-xkbcommon-$V" -Denable-tools=false -Denable-x11=false -Denable-wayland=false -Denable-docs=false \
    -Denable-xkbregistry=false -Denable-bash-completion=false -Dxkb-config-root=/usr/share/X11/xkb \
    -Dx-locale-root=/usr/share/X11/locale
mkdir -p "$ST/usr/share/X11"
cp -R /ports/libxkbcommon/xkb "$ST/usr/share/X11/xkb"
bi_done "$SRC/libxkbcommon-xkbcommon-$V/LICENSE"
IN
