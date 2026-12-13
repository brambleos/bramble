#!/bin/sh
set -eu
version=0.17.5
sha256=2dca25c0e0c837ddf00b52011b3f82cac1e4ddd3ad018227806b0c2288864acc
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libass
rm -rf "$work/libass-$version"
bramble_fetch "$work" "libass-$version.tar.xz" "$sha256" \
    "https://github.com/libass/libass/releases/download/$version/libass-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libass "$version" "freetype,fribidi,harfbuzz,fontconfig"
for pc in freetype2 fribidi harfbuzz fontconfig; do
    pkg-config --exists "$pc" || { echo "!! libass needs $pc in $root; build it first" >&2; exit 1; }
done
cd "$work/libass-$version"
# libass asks for asm explicitly, and its x86_64 asm is NASM source, so the request is only made where
# the asm can be built: aarch64's is compiler-built, and x86_64 needs nasm on PATH.
asm=--enable-asm
[ "$PORT_ARCH" = aarch64 ] || [ -n "$(command -v nasm 2>/dev/null)" ] || asm=--disable-asm
bramble_lib_configure --with-pic --enable-fontconfig --disable-libunibreak $asm
# The assembly is a speed-up, not a correctness requirement, so a build that asked for it must have
# it; a build that could not ask (no nasm on x86_64) is allowed to come out without it.
case $asm in
    --enable-asm) grep -q '^#define CONFIG_ASM 1' config.h || { echo "!! libass was built without its $PORT_ARCH assembly" >&2; exit 1; } ;;
esac
bramble_lib_abi
bramble_lib_finish COPYING
