#!/bin/sh
set -eu
version=1.26.0
sha256=64176eaa46e4969903e286f8e5ef8331affc17fdf03ac9b58381d2b23162b7a3
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../hosttools/meson.sh"
. "$dir/scanner.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp wayland
bramble_meson_tools
rm -rf "$work/wayland-$version"
bramble_fetch "$work" "wayland-$version.tar.xz" "$sha256" \
    "https://gitlab.freedesktop.org/-/project/121/uploads/5f5d2e19a230e8b8250d9a7c2f280846/wayland-$version.tar.xz"
bramble_wayland_scanner
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start wayland "$version" libffi
cd "$work/wayland-$version"
unset PKG_CONFIG_SYSROOT_DIR
bramble_lib_meson -Dscanner=false -Dtests=false -Ddocumentation=false -Ddtd_validation=false \
    -Dbuild.pkg_config_path="$work/wayland-host/lib/pkgconfig"
bramble_lib_finish COPYING
