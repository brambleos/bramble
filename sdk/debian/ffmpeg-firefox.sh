#!/bin/sh
# The FFmpeg that Firefox loads for H.264 and AAC.
#
# Debian's libavcodec.so.61 costs 84 MiB once its DT_NEEDED closure is followed,
# because a distro package must carry every codec, encoder and GPU backend it was
# configured with, and a browser cannot leave those out. This is the same upstream
# source the ports tree already pins, configured the other way round: shared,
# decoders only, nothing else, and with the x86 assembler in because speed matters
# more than size here. LGPL only; the licence test below is the port's.
#
#   sdk/debian/ffmpeg-firefox.sh OUTDIR gnu-target ["extra cflags"]
#
# OUTDIR gets usr/lib/libavcodec.so.62, libavutil.so.60 and the licence text
# under usr/share. libswresample is not built: neither Firefox nor libavcodec
# names one of its symbols. nasm comes from the build machine (on this Mac,
# Homebrew's) and nothing of it ships.
set -eu
[ $# -ge 2 ] || { echo "usage: $0 OUTDIR gnu-target [cflags]" >&2; exit 2; }
out=$1
triple=$2
tune=${3:--O3}
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
work=${FFMPEG_FIREFOX_WORK:-/tmp/ffbuild}

# One FFmpeg in the tree: the version and its hash are the port's, read here
# rather than repeated.
pin=$dir/../ports/ffmpeg/build.sh
[ -f "$pin" ] || { echo "!! $pin not found; the pinned version lives there" >&2; exit 1; }
version=$(sed -n 's/^version=//p' "$pin" | head -1)
sha256=$(sed -n 's/^sha256=//p' "$pin" | head -1)
[ -n "$version" ] && [ -n "$sha256" ] || { echo "!! no pinned version in $pin" >&2; exit 1; }

. "$dir/../ports/fetch.sh"
. "$dir/../ports/lib.sh"   # for bramble_strip, the same stripper the ports use
# The ports cd around while they build, so both directories are resolved to
# absolute paths once, however the caller spelled them.
work=$(bramble_abs "$work")
out=$(bramble_abs "$out")
mkdir -p "$work"
cd "$work"
rm -rf "ffmpeg-$version"
bramble_fetch "$work" "ffmpeg-$version.tar.xz" "$sha256" "https://ffmpeg.org/releases/ffmpeg-$version.tar.xz"

case $triple in
    x86_64-*) arch=x86_64 ;;
    aarch64-*) arch=aarch64 ;;
    *) echo "!! unknown target $triple" >&2; exit 2 ;;
esac
if [ "$arch" = x86_64 ]; then
    command -v nasm >/dev/null || { echo "!! nasm is needed for the x86 assembler; on this Mac it comes from Homebrew" >&2; exit 1; }
fi

cd "ffmpeg-$version"
nmtool="zig nm"
command -v gnmsp >/dev/null 2>&1 && nmtool="nm -g"
# zig carries its own glibc headers and startup files, so no sysroot. The target
# libc is not the host's, so configure has to be told this is a cross build even
# when the CPU matches.
# The flags are the positional parameters, so the licence file can repeat the
# configure line exactly as it ran.
set -- \
    --prefix=/usr --libdir=/usr/lib \
    --cc="zig cc -target $triple" --cxx="zig c++ -target $triple" \
    --ar=ar --ranlib=ranlib --nm="$nmtool" --pkg-config=pkg-config \
    --target-os=linux --arch=$arch --enable-cross-compile \
    --enable-shared --disable-static --enable-pic \
    --disable-programs --disable-doc \
    --disable-everything \
    --enable-avcodec \
    --disable-swresample \
    --disable-avformat --disable-avdevice --disable-avfilter --disable-swscale \
    --disable-gpl --disable-nonfree --disable-version3 \
    --disable-network --disable-autodetect --enable-pthreads \
    --disable-debug --disable-stripping \
    --enable-decoder=h264 --enable-decoder=aac --enable-decoder=aac_fixed --enable-decoder=aac_latm \
    --enable-parser=h264 --enable-parser=aac --enable-parser=aac_latm \
    --enable-bsf=extract_extradata,aac_adtstoasc,h264_metadata \
    --extra-cflags="$tune" --extra-ldflags="$tune"
env -u CFLAGS -u CXXFLAGS -u LDFLAGS -u CPATH -u C_INCLUDE_PATH -u LIBRARY_PATH \
./configure "$@" >configure.log 2>&1 \
    || { tail -40 configure.log; tail -40 ffbuild/config.log 2>/dev/null; exit 1; }
grep -q '^License: LGPL version 2.1 or later' configure.log \
    || { echo "!! ffmpeg is not configured as LGPL 2.1+" >&2; exit 1; }
if [ "$arch" = x86_64 ]; then
    grep -Eq '^x86 assembler +nasm' configure.log \
        || { echo "!! configure did not take nasm: $(grep -i 'assembler' configure.log | head -3)" >&2; exit 1; }
    grep -q '^HAVE_X86ASM=yes' ffbuild/config.mak || { echo "!! the x86 assembler is off" >&2; exit 1; }
    grep -q '^HAVE_INLINE_ASM=yes' ffbuild/config.mak || { echo "!! inline asm is off" >&2; exit 1; }
fi
# zig's glibc bundle still ships a sys/sysctl.h shim that glibc 2.41 itself does
# not install, so configure finds the header and libavutil/cpu.c then asks for it.
# CPU flags come from /proc/cpuinfo on Linux anyway.
sed 's/^#define HAVE_SYSCTL 1$/#define HAVE_SYSCTL 0/' config.h > config.h.new && mv config.h.new config.h
make -j"$(sysctl -n hw.ncpu 2>/dev/null || nproc)" >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$out"
mkdir -p "$out/usr/lib" "$out/usr/share/doc"
make install DESTDIR="$out" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
cd "$out/usr/lib"
rm -rf pkgconfig
find . -maxdepth 1 -name 'lib*.so' -type l -delete   # no dev symlink; Firefox dlopens the soname
rm -rf "$out/usr/include" "$out/usr/share/ffmpeg"
# bramble_strip is llvm-strip from the rust sysroot. --strip-all on a shared
# object drops the static symbol table and the debug sections and keeps .dynsym,
# which is all a dlopen-ing caller reads.
strip_tool=$(bramble_strip)
for so in lib*.so.[0-9]*; do
    [ -f "$so" ] && [ ! -L "$so" ] || continue
    "$strip_tool" --strip-all "$so"
done

# Licence text the way the other packages carry it: the LGPL 2.1 once, and one
# short copyright per library saying what it is and how it was configured.
mkdir -p "$out/usr/share/common-licenses"
cp "$work/ffmpeg-$version/COPYING.LGPLv2.1" "$out/usr/share/common-licenses/LGPL-2.1"
# One copyright per library, named the way Debian names the package that would
# carry it: libavcodec62 and libavutil60. The licence text itself is
# the tree's own /usr/share/common-licenses/LGPL-2.1, which debian-base installs;
# this script ships a copy for a tree that does not have it.
for so in $(ls "$out/usr/lib" | grep -E '\.so\.[0-9]' | sed 's/\(lib[a-z0-9]*\)\.so\.\([0-9]*\).*/\1\2/' | sort -u); do
    d="$out/usr/share/doc/$so"; mkdir -p "$d"
    {
        echo "Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/"
        echo "Upstream-Name: FFmpeg"
        echo "Upstream-Version: $version"
        echo "Source: https://ffmpeg.org/releases/ffmpeg-$version.tar.xz"
        echo "License: LGPL-2.1+"
        echo "License-Full-Text: /usr/share/common-licenses/LGPL-2.1"
        echo
        echo "Files: ${so}/lib*.so.*"
        echo " Built from FFmpeg $version as a decoder-only shared library for"
        echo " Firefox's platform decoder module, on $(uname -sm), target $triple,"
        if [ "$arch" = x86_64 ]; then
            echo " cflags \"$tune\", assembler: $(nasm -v 2>/dev/null) on the build"
            echo " machine (not shipped)."
        else
            echo " cflags \"$tune\", no external assembler: the $arch paths are"
            echo " inline asm, assembled by the same compiler as the rest."
        fi
        echo " Configure line:"
        printf '%s ' "$@" | fold -s -w 76 | sed 's/^/   /'
    } > "$d/copyright"
done
ls -l "$out/usr/lib"
find "$out/usr/share" -type f | sed "s|^|  |"
