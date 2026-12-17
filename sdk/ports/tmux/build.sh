#!/bin/sh
set -eu

version=3.8a
# A package version is numbers only, so the letter of a tmux release becomes the next part.
pkgversion=3.8.1
sha256=fabf29af2d69e2760f3d07aed912f281907290a25ec4459e31e4b8cff154d0c9
curses_version=6.6
event_version=2.1.13-stable

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/tmux-$version
curses=$work/ncursesw-$curses_version
event=$work/libevent-inst-$event_version

pack_tmux() {
    "$pack" "$src/tmux" "$out/tmux.app" --name tmux --version "$pkgversion" --permissions home,drives,shell --launchpad no --stack 4M
    echo "$pkgversion" > "$out/tmux.version"
}

stamp=$(cat "$0" "$dir/../ncurses/build.sh" "$dir/../libevent/build.sh" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/tmux.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/tmux" ]; then
    pack_tmux
    exit 0
fi
rm -f "$work/tmux.built"
sh "$dir/../ncurses/build.sh" "$work" "$tool" "$pack" "$out"
sh "$dir/../libevent/build.sh" "$work" "$tool" "$pack" "$out"
rm -rf "$src"
bramble_fetch "$work" "tmux-$version.tar.gz" "$sha256" "https://github.com/tmux/tmux/releases/download/$version/tmux-$version.tar.gz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --enable-static --disable-utf8proc --disable-systemd \
    --disable-cgroups --disable-sixel --disable-jemalloc \
    LIBEVENT_CFLAGS="-I$event/include" LIBEVENT_LIBS="-L$event/lib -levent_core" \
    LIBEVENT_CORE_CFLAGS="-I$event/include" LIBEVENT_CORE_LIBS="-L$event/lib -levent_core" \
    LIBTINFO_CFLAGS="-I$curses/include/ncursesw -I$curses/include" LIBTINFO_LIBS="-L$curses/lib -lncursesw" \
    LIBNCURSES_CFLAGS="-I$curses/include/ncursesw -I$curses/include" LIBNCURSES_LIBS="-L$curses/lib -lncursesw" \
    CPPFLAGS="-I$event/include -I$curses/include" LDFLAGS="-L$event/lib -L$curses/lib -Wl,--strip-all" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
file tmux | grep -q "$PORT_FILE_ARCH" || { echo "!! tmux is not an $PORT_ARCH binary" >&2; exit 1; }
pack_tmux
echo "$stamp" > "$work/tmux.built"
