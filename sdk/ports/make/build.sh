#!/bin/sh
set -eu

version=4.4.1
sha256=dd16fb1d67bfab79a72f5e8390735c49e3e8e70b4945a15ab1f81ddb78658fb3

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/make-$version

pack_make() {
    "$pack" "$src/make" "$out/make.app" --name make --version "$version" --permissions home,drives,shell --launchpad no --stack 4M
    echo "$version" > "$out/make.version"
}

stamp=$(cat "$0" "$dir/../compat/shcwd.c" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/make.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/make" ] && [ -f "$work/usr/share/man/man1/make.1" ]; then
    pack_make
    exit 0
fi
rm -f "$work/make.built"
rm -rf "$src"
bramble_fetch "$work" "make-$version.tar.gz" "$sha256" "https://ftp.gnu.org/gnu/make/make-$version.tar.gz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
"$CC" -O2 -c "$dir/../compat/shcwd.c" -o "$work/compat-shcwd.o"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --disable-nls --without-guile --without-dmalloc --disable-posix-spawn \
    LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)" LIBS="$work/compat-shcwd.o" >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 MAKEINFO=true >make.log 2>&1 || { tail -40 make.log; exit 1; }
file make | grep -q "$PORT_FILE_ARCH" || { echo "!! make is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/doc/make.1"
pack_make
echo "$stamp" > "$work/make.built"
