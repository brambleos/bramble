#!/bin/sh
# Info-ZIP's zip and unzip as Bramble apps. This is the permissive-licence half of the archive set:
# the Info-ZIP licence is BSD-like and expressly allows redistributing compiled binaries, which is
# what a static .app is. See README.md next to this script for where the sources come from.
#
# Neither tree uses autoconf. `unix/Makefile` has a hand-written probe, `unix/configure`, which
# compiles and *runs* test programs; cross-compiling, it cannot run them and would silently turn off
# large-file support on musl. So the port skips the probe and passes the flag set a Linux libc is
# known to want, the same one distribution packages pass. `-std=gnu89` is not cosmetic: both trees
# are K&R-era C, and without it a modern compiler mis-detects memset and zip declares its own.
#
#   sh build.sh <work-dir> <tool-wrapper-dir> <pack> <out-dir>

set -eu

zip_version=3.0
zip_sha256=f0e8bb1f9b7eb0b01285495a2699df3a4b766784c1765a8f1aeedf63c0806369
unzip_version=6.0
unzip_sha256=036d96991646d0449ed0aa952e4fbe21b476ce994abc276e49d30e686708bd37

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
zip_src=$work/zip30
unzip_src=$work/unzip60
bramble_stamp "$work" zip "$0" "$out/zip.app" "$out/unzip.app"

eval "$(bramble_tool)"

# -DNO_LCHMOD keeps unzip off lchmod(), which musl only grew recently; -DDATE_FORMAT=DF_YMD is the
# ISO-ish order Bramble's own desktop shows. bzip2 members are not compiled in either way, so no
# -DUSE_BZIP2 and no -lbz2.
flags="-I. -DUNIX -O2 -Wno-date-time -D_LARGEFILE_SOURCE -D_FILE_OFFSET_BITS=64 -DLARGE_FILE_SUPPORT -DUIDGID_NOT_16BIT -DUNICODE_SUPPORT -DHAVE_DIRENT_H -DHAVE_TERMIOS_H"
unzip_flags="-I. -DUNIX -O2 -Wno-date-time -D_LARGEFILE_SOURCE -D_FILE_OFFSET_BITS=64 -DWILD_STOP_AT_DIR -DLARGE_FILE_SUPPORT -DUNICODE_SUPPORT -DUNICODE_WCHAR -DUTF8_MAYBE_NATIVE -DNO_LCHMOD -DDATE_FORMAT=DF_YMD -DNATIVE"
link="-static -Wl,--strip-all"

bramble_fetch "$work" zip30.tar.gz "$zip_sha256" \
    https://distfiles.macports.org/zip/zip30.tgz \
    https://downloads.sourceforge.net/infozip/zip30.tar.gz
cd "$zip_src"
make -f unix/Makefile -B zips CC="$CC" CPP="$CC -E" CFLAGS="-std=gnu89 $flags" \
    LFLAGS1="$link" LFLAGS2="" OBJA="" OCRCU8="crc32_.o" OCRCTB="" \
    BINDIR=/usr MANDIR=man >"$work/zip-build.log" 2>&1 \
    || { tail -40 "$work/zip-build.log"; exit 1; }
file zip | grep -q "$PORT_FILE_ARCH" || { echo "!! zip is not an $PORT_ARCH binary" >&2; exit 1; }

bramble_fetch "$work" unzip60.tar.gz "$unzip_sha256" \
    https://distfiles.macports.org/unzip/unzip60.tar.gz \
    https://downloads.sourceforge.net/infozip/unzip60.tar.gz
cd "$unzip_src"
# LOCAL_UNZIP is the Makefile's own hook for adding compile flags without editing it.
make -f unix/Makefile -B unzips CC="$CC" LOCAL_UNZIP="-std=gnu89 $unzip_flags" \
    CFLAGS="-std=gnu89 $unzip_flags" LF2="$link" LFLAGS1="" D_USE_BZ2= L_BZ2= \
    prefix=/usr MANDIR=man >"$work/unzip-build.log" 2>&1 \
    || { tail -40 "$work/unzip-build.log"; exit 1; }
file unzip | grep -q "$PORT_FILE_ARCH" || { echo "!! unzip is not an $PORT_ARCH binary" >&2; exit 1; }

"$pack" "$zip_src/zip" "$out/zip.app" --name zip --version "$zip_version" \
    --permissions home,drives,shell --launchpad no --stack 2M
"$pack" "$unzip_src/unzip" "$out/unzip.app" --name unzip --version "$unzip_version" \
    --permissions home,drives --launchpad no --stack 4M
echo "$zip_version" > "$out/zip.version"
echo "$unzip_version" > "$out/unzip.version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
