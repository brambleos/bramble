#!/bin/sh
set -eu
version=1.50
sha256=4460c20cfcf68b994a5ee206ed15fc19ad312f16c96075186e83b0e3f4aa48a5
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../hosttools/meson.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp wayland-protocols
bramble_meson_tools
rm -rf "$work/wayland-protocols-$version"
bramble_fetch "$work" "wayland-protocols-$version.tar.xz" "$sha256" \
    "https://gitlab.freedesktop.org/-/project/2891/uploads/b09ec29f7a671bffbfa8896065864a04/wayland-protocols-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start wayland-protocols "$version"
cd "$work/wayland-protocols-$version"
bramble_lib_meson -Dtests=false
mkdir -p "$stage/usr/lib/pkgconfig"
mv "$stage/usr/share/pkgconfig/wayland-protocols.pc" "$stage/usr/lib/pkgconfig/"
bramble_lib_finish COPYING
