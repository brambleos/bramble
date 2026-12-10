#!/bin/sh
set -eu
version=1.34.1
sha256=e96ff1978a60511fa2e23c06bcd056d81f57e2a11de7d3dcbbaca71975fcb0ad
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
[ -f "$out/mpg123.app" ] || rm -f "$work/mpg123.lib-built"
bramble_lib_stamp mpg123
rm -rf "$work/mpg123-$version" "$work/mpg123-$version-oss"
bramble_fetch "$work" "mpg123-$version.tar.bz2" "$sha256" \
    "https://www.mpg123.de/download/mpg123-$version.tar.bz2" \
    "https://downloads.sourceforge.net/project/mpg123/mpg123/$version/mpg123-$version.tar.bz2"
cp -R "$work/mpg123-$version" "$work/mpg123-$version-oss"
cd "$work"
eval "$("$tool" env)"
bramble_lib_start mpg123 "$version"
cd "$work/mpg123-$version"
bramble_lib_configure --with-pic --disable-components --enable-libmpg123 --with-cpu=aarch64 --disable-modules
bramble_lib_abi
cd "$work/mpg123-$version-oss"
./configure --host=aarch64-linux-musl --prefix=/usr --disable-shared --enable-static --with-cpu=aarch64 \
    --disable-modules --with-audio=oss --with-default-audio=oss --disable-network LDFLAGS="-static" >configure.log 2>&1 \
    || { tail -40 configure.log; exit 1; }
grep -q 'Detected audio support .. oss' configure.log || { echo "!! mpg123 found no sys/soundcard.h, so it has no OSS output" >&2; exit 1; }
make -j4 src/mpg123 >make.log 2>&1 || { tail -40 make.log; exit 1; }
strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip | head -1)
"$strip_tool" --strip-all src/mpg123
file src/mpg123 | grep -q "ARM aarch64" || { echo "!! mpg123 is not an aarch64 program" >&2; exit 1; }
"$pack" src/mpg123 "$out/mpg123.app" --name mpg123 --version "$version" --permissions home,drives --launchpad no --stack 1M
cd "$work/mpg123-$version"
bramble_lib_finish COPYING
