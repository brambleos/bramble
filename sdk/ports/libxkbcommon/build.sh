#!/bin/sh
set -eu
version=1.13.3
sha256=b50339154ec5351fe985cfa874cd3367e1e656b2688a1f23f3ed856fbb94d6f2
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../hosttools/meson.sh"
. "$dir/../hosttools/bison.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libxkbcommon
bramble_meson_tools
bramble_bison_tool
rm -rf "$work/libxkbcommon-xkbcommon-$version"
bramble_fetch "$work" "libxkbcommon-$version.tar.gz" "$sha256" \
    "https://github.com/xkbcommon/libxkbcommon/archive/refs/tags/xkbcommon-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libxkbcommon "$version"
cd "$work/libxkbcommon-xkbcommon-$version"
bramble_lib_meson -Denable-tools=false -Denable-x11=false -Denable-wayland=false -Denable-docs=false \
    -Denable-xkbregistry=false -Denable-bash-completion=false -Dxkb-config-root=/usr/share/X11/xkb \
    -Dx-locale-root=/usr/share/X11/locale
bramble_lib_finish LICENSE
