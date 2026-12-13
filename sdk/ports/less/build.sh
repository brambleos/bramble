#!/bin/sh
set -eu

version=710
sha256=d1008fb78dcae1323ddab664bcb352a61f022b1b131bd8018548e021d975ec7a
curses_version=6.6
curses_sha256=355b4cbbed880b0381a04c46617b7656e362585d52e9cf84a67e2009b749ff11

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/less-$version
curses=$work/less-curses
bin=$src/less

pack_all() {
    "$pack" "$bin" "$out/less.app" --name less --version "$version" \
        --permissions home,drives,shell --launchpad no --stack 1M
    echo "$version" > "$out/less.version"
}

if bramble_current "$work" less "$script" "$bin" "$work/usr/share/man/man1/less.1"; then
    pack_all
    exit 0
fi

rm -rf "$src" "$curses" "$work/ncurses-$curses_version"
bramble_fetch "$work" "ncurses-$curses_version.tar.gz" "$curses_sha256" \
    "https://ftp.gnu.org/gnu/ncurses/ncurses-$curses_version.tar.gz"
bramble_fetch "$work" "less-$version.tar.gz" "$sha256" \
    "https://www.greenwoodsoftware.com/less/less-$version.tar.gz"
mkdir -p "$curses/host" "$curses/sysroot"
mv "$work/ncurses-$curses_version" "$curses/src"
build=$(sh "$curses/src/config.guess")
cp -R "$curses/src" "$curses/native"
cp -R "$curses/src" "$curses/cross"

cd "$curses/native"
env -u CC -u CFLAGS -u LDFLAGS ./configure --without-shared --without-debug --without-ada --without-cxx \
    --without-cxx-binding --without-manpages --without-tests --enable-widec >configure.log 2>&1 \
    || { tail -20 configure.log; exit 1; }
make -j4 -C include >make.log 2>&1 && make -j4 -C ncurses >>make.log 2>&1 \
    && make -j4 -C progs tic infocmp >>make.log 2>&1 || { tail -20 make.log; exit 1; }
cp progs/tic progs/infocmp "$curses/host/"

hostcc=$(command -v cc)
cd "$work"
eval "$(bramble_tool)"
cd "$curses/cross"
./configure --host=$PORT_HOST --build="$build" --prefix="$curses/sysroot" \
    --without-shared --without-debug --without-ada --without-cxx --without-cxx-binding --without-manpages \
    --without-progs --without-tests --without-pkg-config --with-termlib \
    --enable-widec --disable-database --disable-db-install --disable-home-terminfo --disable-stripping \
    --with-fallbacks=xterm-256color,xterm,linux,vt100,dumb --with-tic-path="$curses/host/tic" \
    --with-infocmp-path="$curses/host/infocmp" --with-build-cc="$hostcc" >configure.log 2>&1 \
    || { tail -20 configure.log; exit 1; }
make -j4 libs >make.log 2>&1 && make install.libs >>make.log 2>&1 || { tail -20 make.log; exit 1; }

cd "$src"
./configure --host=$PORT_HOST --build="$build" --prefix=/usr --with-regex=posix --with-editor=nano \
    CPPFLAGS="-I$curses/sysroot/include/ncursesw -I$curses/sysroot/include" \
    LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$curses/sysroot/lib")" >configure.log 2>&1 \
    || { tail -20 configure.log; exit 1; }
make -j4 less >make.log 2>&1 || { tail -30 make.log; exit 1; }
file "$bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! less is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/less.nro=less.1"
pack_all
bramble_built "$work" less "$script"
