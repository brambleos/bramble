#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
work=$1
tool=$2
pack=$3
out=$4
root=$work/root
scanner=$work/wayland-host/bin/wayland-scanner
[ -f "$root/usr/lib/pkgconfig/wayland-client.pc" ] && [ -x "$scanner" ] || { echo "!! build the Wayland ports first with make wayland-libs" >&2; exit 1; }
gen=$work/kiosk-client
rm -rf "$gen"
mkdir -p "$gen" "$out"
xml=$root/usr/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml
"$scanner" client-header "$xml" "$gen/xdg-shell-client-protocol.h"
"$scanner" private-code "$xml" "$gen/xdg-shell-protocol.c"
cd "$gen"
eval "$("$tool" env)"
PKG_CONFIG_SYSROOT_DIR=$root
PKG_CONFIG_LIBDIR=$root/usr/lib/pkgconfig
PKG_CONFIG_PATH=
export PKG_CONFIG_SYSROOT_DIR PKG_CONFIG_LIBDIR PKG_CONFIG_PATH
$CC -O2 -Wall -Werror -I"$gen" $(pkg-config --cflags wayland-client) "$dir/wlkiosk.c" xdg-shell-protocol.c -o wlkiosk $(pkg-config --static --libs wayland-client)
"$pack" wlkiosk "$out/wlkiosk.app" --name wlkiosk --version 1.0.0 --title "Kiosk Wayland Test" --launchpad yes --stack 1M > /dev/null
