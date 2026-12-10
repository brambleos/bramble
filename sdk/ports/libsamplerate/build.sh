#!/bin/sh
set -eu
version=0.2.2
sha256=3258da280511d24b49d6b08615bbe824d0cacc9842b0e4caf11c52cf2b043893
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libsamplerate
rm -rf "$work/libsamplerate-$version"
bramble_fetch "$work" "libsamplerate-$version.tar.xz" "$sha256" \
    "https://github.com/libsndfile/libsamplerate/releases/download/$version/libsamplerate-$version.tar.xz"
cd "$work"
eval "$("$tool" env)"
bramble_lib_start libsamplerate "$version"
cd "$work/libsamplerate-$version"
./configure --host=aarch64-linux-musl --prefix=/usr --disable-shared --enable-static --with-pic --disable-sndfile \
    --disable-alsa --disable-fftw >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
make -j4 src/libsamplerate.la >make.log 2>&1 || { tail -40 make.log; exit 1; }
make install-libLTLIBRARIES install-includeHEADERS install-pkgconfigDATA DESTDIR="$stage" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
bramble_lib_abi
bramble_lib_finish COPYING
