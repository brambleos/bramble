#!/bin/sh
set -eu
version=8.1.4
sha256=8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
[ -f "$out/ffmpeg.app" ] || rm -f "$work/ffmpeg.lib-built"
bramble_lib_stamp ffmpeg
rm -rf "$work/ffmpeg-$version" "$work/ffmpeg-$version-oss"
bramble_fetch "$work" "ffmpeg-$version.tar.xz" "$sha256" "https://ffmpeg.org/releases/ffmpeg-$version.tar.xz"
cp -R "$work/ffmpeg-$version" "$work/ffmpeg-$version-oss"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start ffmpeg "$version" zlib
[ -f "$root/usr/include/zlib.h" ] || { echo "!! ffmpeg links zlib; build the zlib package first" >&2; exit 1; }
cd "$work/ffmpeg-$version"
./configure --prefix=/usr --libdir=/usr/lib --enable-cross-compile --arch=$PORT_CPU --target-os=linux \
    --cc="$CC" --cxx="$CXX" --ar="$AR" --ranlib="$RANLIB" --nm="nm -g" --pkg-config=pkg-config \
    --enable-static --disable-shared --enable-pic --disable-debug --disable-stripping \
    --disable-gpl --disable-nonfree --disable-version3 \
    --disable-programs --disable-doc --disable-avdevice --disable-avfilter --disable-network --disable-encoders --disable-muxers \
    --disable-autodetect --enable-pthreads --enable-zlib --enable-iconv \
    --extra-cflags="${PORT_TUNE:-} -I$root/usr/include" --extra-ldflags="-L$root/usr/lib" >configure.log 2>&1 \
    || { tail -40 configure.log; tail -40 ffbuild/config.log 2>/dev/null; exit 1; }
grep -q '^License: LGPL version 2.1 or later' configure.log || { echo "!! ffmpeg is not configured as LGPL 2.1+" >&2; exit 1; }
make -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
make install DESTDIR="$stage" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
rm -rf "$stage/usr/share/ffmpeg"
for pc in "$stage"/usr/lib/pkgconfig/*.pc; do
    sed "s| -L$root/usr/lib||g; s|-I$root/usr/include||g" "$pc" > "$pc.new" && mv "$pc.new" "$pc"
done
bramble_lib_abi
cd "$work/ffmpeg-$version-oss"
./configure --prefix=/usr --enable-cross-compile --arch=$PORT_CPU --target-os=linux \
    --cc="$CC" --cxx="$CXX" --ar="$AR" --ranlib="$RANLIB" --nm="nm -g" --pkg-config=pkg-config \
    --enable-static --disable-shared --disable-debug --disable-doc \
    --disable-gpl --disable-nonfree --disable-version3 \
    --disable-ffplay --disable-ffprobe --disable-network --disable-autodetect --enable-pthreads --enable-zlib --enable-iconv \
    --disable-encoders --enable-encoder=pcm_s16le,pcm_s16be,pcm_u8,pcm_f32le,flac \
    --disable-muxers --enable-muxer=wav,null,s16le,flac \
    --disable-indevs --disable-outdevs --enable-outdev=oss \
    --extra-cflags="${PORT_TUNE:-} -I$root/usr/include" --extra-ldflags="-L$root/usr/lib -static${PORT_PIE_LINK:+ $PORT_PIE_LINK}" >configure.log 2>&1 \
    || { tail -40 configure.log; tail -40 ffbuild/config.log 2>/dev/null; exit 1; }
grep -q '^License: LGPL version 2.1 or later' configure.log || { echo "!! the ffmpeg program is not configured as LGPL 2.1+" >&2; exit 1; }
sed -n '/^Enabled outdevs:/,/^$/p' configure.log | grep -qw oss || { echo "!! ffmpeg found no sys/soundcard.h, so it has no OSS output" >&2; exit 1; }
make -j4 ffmpeg >make.log 2>&1 || { tail -40 make.log; exit 1; }
strip_tool=$(bramble_strip)
"$strip_tool" --strip-all -o ffmpeg.stripped ffmpeg
file ffmpeg.stripped | grep -q "$PORT_FILE_ARCH" || { echo "!! ffmpeg is not an $PORT_ARCH program" >&2; exit 1; }
"$pack" ffmpeg.stripped "$out/ffmpeg.app" --name ffmpeg --version "$version" --permissions home,drives --launchpad no --stack 8M
cd "$work/ffmpeg-$version"
bramble_lib_finish COPYING.LGPLv2.1 LICENSE.md
