#!/bin/sh
set -eu
version=3.5.10
sha256=809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp openssl
rm -rf "$work/openssl-$version"
bramble_fetch "$work" "openssl-$version.tar.gz" "$sha256" \
    "https://github.com/openssl/openssl/releases/download/openssl-$version/openssl-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start openssl "$version"
cd "$work/openssl-$version"
[ "$(command -v cc)" = "$CC" ] || { echo "!! cc is not the Bramble compiler" >&2; exit 1; }
env -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS ./Configure "linux-$PORT_CMAKE_PROCESSOR" --prefix=/usr --libdir=lib --openssldir=/etc/ssl \
    no-shared no-tests no-docs no-apps no-module no-dso no-engine no-async no-afalgeng no-devcryptoeng \
    ${PORT_TUNE:+$PORT_TUNE }-O2 -g0 -fPIC CC=cc AR="$AR" RANLIB="$RANLIB" >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
make -j8 build_libs >make.log 2>&1 || { tail -40 make.log; exit 1; }
make install_dev DESTDIR="$stage" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
for f in libcrypto.a libssl.a pkgconfig/openssl.pc pkgconfig/libssl.pc pkgconfig/libcrypto.pc; do
    [ -f "$stage/usr/lib/$f" ] || { echo "!! openssl did not install $f" >&2; exit 1; }
done
grep -qF "$work" "$stage/usr/lib/libcrypto.a" && { echo "!! build paths leaked into libcrypto.a" >&2; exit 1; }
bramble_lib_finish LICENSE.txt
