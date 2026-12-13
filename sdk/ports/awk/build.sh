#!/bin/sh
set -eu

version=20261106
sha256=1b354fe6fa0089a959ef912085e7a064236d15a7d3c9e6ce86456c3b87d3f464

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/awk-$version
bin=$src/a.out

pack_all() {
    for name in awk; do
        "$pack" "$bin" "$out/$name.app" --name "$name" --version "$version" \
            --permissions home,drives,shell --launchpad no --stack 4M
        echo "$version" > "$out/$name.version"
    done
}

if bramble_current "$work" awk "$script" "$bin" "$work/usr/share/man/man1/awk.1"; then
    pack_all
    exit 0
fi

rm -rf "$src"
bramble_fetch "$work" "$version.tar.gz" "$sha256" \
    "https://github.com/onetrueawk/awk/archive/refs/tags/$version.tar.gz"
cd "$src"
make HOSTCC=cc CFLAGS=-O2 YACC="bison -d" maketab >host.log 2>&1 || { tail -30 host.log; exit 1; }
cd "$work"
eval "$(bramble_tool)"
cd "$src"
make CC="$CC" HOSTCC=cc CFLAGS="$(bramble_cflags -O2)" YACC="bison -d" ALLOC="-static -Wl,--strip-all" a.out >make.log 2>&1 \
    || { tail -30 make.log; exit 1; }
file "$bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! awk is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/awk.1"
pack_all
bramble_built "$work" awk "$script"
