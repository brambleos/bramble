#!/bin/sh
set -eu

version=5.8.5
sha256=7393bd41ebac79c9817547f27b599a55db5574978f5902453f5a9e6665fec789
memlimit_mib=192

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/xz-$version
bin=$src/src/xz/xz

pack_all() {
    for name in xz unxz xzcat; do
        "$pack" "$bin" "$out/$name.app" --name "$name" --version "$version" \
            --permissions home,drives --launchpad no --stack 1M
        echo "$version" > "$out/$name.version"
    done
}

if bramble_current "$work" xz "$script" "$bin" "$work/usr/share/man/man1/xz.1"; then
    pack_all
    exit 0
fi

rm -rf "$src"
bramble_fetch "$work" "xz-$version.tar.gz" "$sha256" \
    "https://github.com/tukaani-project/xz/releases/download/v$version/xz-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
sed "s/^static uint64_t memlimit_compress = 0;/static uint64_t memlimit_compress = UINT64_C($memlimit_mib) << 20;/" \
    src/xz/hardware.c > hardware.c.new
grep -q "UINT64_C($memlimit_mib)" hardware.c.new || { echo "!! xz: the memory limit default moved" >&2; exit 1; }
mv hardware.c.new src/xz/hardware.c
sed 's/message(V_WARNING, _("Adjusted LZMA/message(V_VERBOSE, _("Adjusted LZMA/' src/xz/coder.c > coder.c.new
[ "$(grep -c 'V_VERBOSE, _("Adjusted LZMA' coder.c.new)" = 2 ] || { echo "!! xz: the dictionary message moved" >&2; exit 1; }
mv coder.c.new src/xz/coder.c
./configure --host=$PORT_HOST --prefix=/usr \
    --disable-shared --enable-static --disable-nls --disable-threads --enable-sandbox=no \
    --disable-xzdec --disable-lzmadec --disable-lzmainfo --disable-lzma-links --disable-scripts \
    --disable-doc \
    ac_cv_func_posix_fadvise=no LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)" >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
file "$bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! xz is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/src/xz/xz.1"
bramble_man_alias "$work" xz.1 unxz xzcat
pack_all
bramble_built "$work" xz "$script"
