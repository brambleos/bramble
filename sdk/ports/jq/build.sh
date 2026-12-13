#!/bin/sh
set -eu

version=1.8.2
sha256=71b8d6e8f5fe81f6c6d0d110e3892251f6ce76ed095abd315e26e6e1193af3af

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/jq-$version

pack_jq() {
    "$pack" "$src/jq" "$out/jq.app" --name jq --version "$version" --permissions home,drives --launchpad no --stack 4M
    echo "$version" > "$out/jq.version"
}

stamp=$(shasum -a 256 "$0" | cut -c1-64)
if [ "$(cat "$work/jq.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/jq" ] && [ -f "$work/usr/share/man/man1/jq.1" ]; then
    pack_jq
    exit 0
fi
rm -f "$work/jq.built"
rm -rf "$src"
bramble_fetch "$work" "jq-$version.tar.gz" "$sha256" "https://github.com/jqlang/jq/releases/download/jq-$version/jq-$version.tar.gz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --disable-shared --enable-static --enable-all-static \
    --with-oniguruma=builtin --disable-docs --disable-maintainer-mode --disable-valgrind \
    LDFLAGS="-Wl,--strip-all" >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
file jq | grep -q "$PORT_FILE_ARCH" || { echo "!! jq is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/jq.1.prebuilt=jq.1"
pack_jq
echo "$stamp" > "$work/jq.built"
