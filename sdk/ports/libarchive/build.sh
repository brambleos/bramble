#!/bin/sh
# libarchive as three Bramble apps: bsdtar (tar, cpio, zip, 7zip and RAR read, plus xar and iso),
# bsdcpio, and bsdunzip. This is the port that brings RAR to Bramble, and it is why there is no
# unrar port: the unRAR licence forbids carrying a RAR *implementation* into an unrestricted free
# program, while libarchive's readers are BSD-2-Clause and shipped in a BSD-licensed tree.
#
# Two caveats inherited from that arrangement, both from upstream's own README rather than from
# anything Bramble measured: RAR is read-only (nothing in the tree writes it), encrypted RAR entries
# are not supported, and multi-volume RAR handling is limited. The README also carries no claim of
# having been written from a published specification, so nobody should repeat that one.
#
# The build is libtoolised, hence --disable-shared; the `=static` on each program asks for a binary
# with the library linked in, and libz comes from the zlib port.
#
#   sh build.sh <work-dir> <tool-wrapper-dir> <pack> <out-dir>

set -eu

version=3.8.11
sha256=a3dc0872b1b39da34dc18ef1b944f0f11ffd37425d70ae04be679279f1cf43d2
zlib_version=1.4

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
src=$work/libarchive-$version
libz=$work/libz-$zlib_version
bramble_stamp "$work" libarchive "$0" "$out/bsdtar.app" "$out/bsdcpio.app" "$out/bsdunzip.app"

if [ ! -f "$libz/lib/libz.a" ]; then
    sh "$dir/../zlib/build.sh" "$work" "$tool" "$pack" "$out"
fi

bramble_fetch "$work" "libarchive-$version.tar.xz" "$sha256" \
    "https://github.com/libarchive/libarchive/releases/download/v${version}/libarchive-$version.tar.xz" \
    "https://libarchive.org/downloads/libarchive-$version.tar.xz"
eval "$(bramble_tool)"
cd "$src"

# Every --without here is a library Bramble does not have: bzip2, lz4, zstd, xz, the two XML readers
# for xar, the hash libraries for mtree, and libb2. gzip members use the static libz above.
./configure --host=$PORT_HOST --prefix=/usr \
    --disable-shared --enable-static \
    --enable-bsdtar=static --enable-bsdcpio=static --enable-bsdunzip=static --disable-bsdcat \
    --with-zlib --without-bz2lib --without-libb2 --without-lz4 --without-zstd --without-lzma \
    --without-lzo2 --without-xml2 --without-expat --without-nettle --without-openssl --without-md \
    --without-mbedtls --without-cng --without-iconv --with-pic \
    CPPFLAGS="-I$libz/include" LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$libz/lib")" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }

# RAR support is the reason this port exists, so check the readers were actually compiled rather than
# configured away by some dependency probe: their objects have to be in the archive the tools linked.
members=$("$AR" t "$src/.libs/libarchive.a" 2>/dev/null || true)
for reader in archive_read_support_format_rar.o archive_read_support_format_rar5.o; do
    case "$members" in
        *$reader*) ;;
        *) echo "!! $reader is missing, so bsdtar cannot read RAR" >&2; exit 1 ;;
    esac
done

# libarchive has installed these at the top of the build tree since 3.8, but the program sources and
# the libtool temporary live in per-program subdirectories, and a libtool wrapper script is
# executable and is not an ELF file, so every candidate is checked for being one.
for app in bsdtar:tar bsdcpio:cpio bsdunzip:unzip; do
    name=${app%%:*}
    sub=${app##*:}
    where=""
    for cand in "$src/$name" "$src/$sub/$name" "$src/$sub/.libs/$name" "$src/.libs/$name"; do
        if [ -x "$cand" ] && file "$cand" | grep -q "$PORT_FILE_ARCH"; then
            where=$cand
            break
        fi
    done
    [ -n "$where" ] || { echo "!! no $PORT_ARCH $name was built" >&2; exit 1; }
    "$pack" "$where" "$out/$name.app" --name "$name" --version "$version" \
        --permissions home,drives --launchpad no --stack 4M
    echo "$version" > "$out/$name.version"
done
echo "$bramble_new_stamp" > "$bramble_stamp_file"
