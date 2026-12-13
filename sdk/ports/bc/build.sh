#!/bin/sh
set -eu

version=7.0.3
sha256=91eb74caed0ee6655b669711a4f350c25579778694df248e28363318e03c7fc4

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/bc-$version
bin=$src/bin/bc

pack_all() {
    for name in bc dc; do
        "$pack" "$bin" "$out/$name.app" --name "$name" --version "$version" \
            --permissions home,drives --launchpad no --stack 1M
        echo "$version" > "$out/$name.version"
    done
}

if bramble_current "$work" bc "$script" "$bin" "$work/usr/share/man/man1/bc.1"; then
    pack_all
    exit 0
fi

rm -rf "$src"
bramble_fetch "$work" "bc-$version.tar.xz" "$sha256" \
    "https://github.com/gavinhoward/bc/releases/download/$version/bc-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
HOSTCC=/usr/bin/cc HOSTCFLAGS=-O2 CFLAGS="$(bramble_cflags -O2)" LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)" \
    ./configure.sh --prefix=/usr --disable-nls --disable-man-pages --disable-generated-tests \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
file "$bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! bc is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/manuals/bc.1" "$src/manuals/dc.1"
pack_all
bramble_built "$work" bc "$script"
