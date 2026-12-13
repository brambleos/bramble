#!/bin/sh
set -eu

version=1.0.8
sha256=ab5a03176ee106d3f0fa90e381da478ddae405918153cca248e682cd0c4a2269

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/bzip2-$version
bin=$src/bzip2

pack_all() {
    for name in bzip2 bunzip2 bzcat; do
        "$pack" "$bin" "$out/$name.app" --name "$name" --version "$version" \
            --permissions home,drives --launchpad no --stack 1M
        echo "$version" > "$out/$name.version"
    done
}

if bramble_current "$work" bzip2 "$script" "$bin" "$src/libbz2.a" "$work/usr/share/man/man1/bzip2.1"; then
    pack_all
    exit 0
fi

rm -rf "$src"
bramble_fetch "$work" "bzip2-$version.tar.gz" "$sha256" \
    "https://sourceware.org/pub/bzip2/bzip2-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
make -j4 CC="$CC" AR="$AR" RANLIB="$RANLIB" \
    CFLAGS="$(bramble_program_cflags -O2 -D_FILE_OFFSET_BITS=64)" LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)" \
    libbz2.a bzip2 >make.log 2>&1 || { tail -30 make.log; exit 1; }
file "$bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! bzip2 is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/bzip2.1"
bramble_man_alias "$work" bzip2.1 bunzip2 bzcat
pack_all
bramble_built "$work" bzip2 "$script"
