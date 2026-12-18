#!/bin/sh
set -eu

# libedit, the BSD line editor that stands in for GNU readline. Python's `readline` module is
# PSF-2.0 (sdk/package-info.txt), and readline itself is GPL, so this is the one Bramble links;
# configure finds it by pkg-config name, `libedit`. Termcap calls land in ncursesw, so the
# library has to have been installed first, and the .pc has to name it: everything here is
# static, so the private dependencies belong in `Libs`.
# The upstream name is the date first; a Bramble package version is numbers in up to four parts,
# so the port carries both.
upstream=20260512-3.1
version=3.1.20260512
sha256=432d5e7ea8b0116dd39f2eca7bc11d0eed77faa6b77ea526ace89907c23ea4a0

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/libedit-$upstream

bramble_lib_stamp libedit
rm -rf "$src"
bramble_fetch "$work" "libedit-$upstream.tar.gz" "$sha256" \
    "https://thrysoee.dk/editline/libedit-$upstream.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libedit "$version"
[ -f "$root/usr/lib/libncursesw.a" ] || { echo "!! libedit wants ncurses, which is not installed" >&2; exit 1; }
cd "$src"
# zig's clang leaves __STDC_ISO_10646__ out of its built-in macros for a musl target even though
# musl's wchar_t is UCS-4, and chartype.h refuses the build without it. The define states what musl
# already is.
CPPFLAGS="$CPPFLAGS -D__STDC_ISO_10646__"
export CPPFLAGS
bramble_lib_configure --disable-gcc-warnings --enable-static --disable-shared
pc="$stage/usr/lib/pkgconfig/libedit.pc"
[ -f "$pc" ] || { echo "!! libedit installed no pkg-config file" >&2; exit 1; }
# Static everything: the library that pulls in termcap has to say so where the linker reads it.
grep -v '^Libs\.private:' "$pc" | sed 's/^Libs: .*/Libs: -L${libdir} -ledit -lncursesw -lm/' > "$pc.new" \
    && mv "$pc.new" "$pc"
find "$stage/usr/lib" -name '*.la' -delete
bramble_lib_finish "$dir/COPYING"
