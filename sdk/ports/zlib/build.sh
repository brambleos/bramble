#!/bin/sh
# Static musl libz for the archive ports that want one. No .app comes out of this port: nothing in
# Bramble runs a library, and every consumer links the archive in, so there is nothing to install and
# nothing to show the user. See sdk/README.md for how zlib itself is licensed.
#
#   sh build.sh <work-dir> <tool-wrapper-dir> <pack> <out-dir>

set -eu

version=1.4
sha256=02dd159783677a749c04adbdd02b55b8a2bcc7e054f51b76b549199a916ad584
url=https://github.com/madler/zlib/releases/download/v${version}/zlib-${version}.tar.gz

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
src=$work/zlib-$version
inst=$work/libz-$version
bramble_stamp "$work" zlib "$0" "$inst/lib/libz.a"

bramble_fetch "$work" "zlib-$version.tar.gz" "$sha256" "$url"
eval "$(bramble_tool)"
cd "$src"

# zlib's configure is hand-written rather than autoconf, and its CHOST variable means a tool prefix,
# so it stays empty here: zig's -target inside CC is what crosses. Two quirks follow from that file:
# it fills AR with the platform archiver and ARFLAGS with its flags, which on macOS is
# /usr/bin/libtool -o, silently leaving every ELF object out of the archive, so the port re-asserts
# all three on the make command line; and `make` on its own also builds the example programs, one of
# which only links against a host libz, so the port asks for the archive by name.
CC="$CC" ./configure --static --prefix="$inst" >/dev/null
make -j4 libz.a AR="$AR" ARFLAGS=rcs RANLIB="$RANLIB" >/dev/null

# A libz.a of nothing does not fail here, it fails as undefined symbols in whatever links it next.
member=$(mktemp -d)
( cd "$member" && "$(bramble_ar "$src/libz.a")" x "$src/libz.a" adler32.o && file adler32.o ) | grep -q "$PORT_FILE_OBJECT" \
    || { echo "!! libz.a holds no $PORT_ARCH objects" >&2; exit 1; }
rm -rf "$member"
mkdir -p "$inst/lib" "$inst/include"
cp -p "$src/libz.a" "$inst/lib/"
cp -p "$src/zlib.h" "$src/zconf.h" "$inst/include/"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
echo "built static libz $version for $PORT_ARCH"
