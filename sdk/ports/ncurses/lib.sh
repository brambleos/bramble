#!/bin/sh
set -eu

# The same ncurses the editors and the terminal multiplexer are built against, installed as a
# library dependency this time: the wide library and the panel one, with the two pkg-config files
# Python's configure looks for. No terminfo database is installed - the kernel side carries the few
# entries the fallback list names - and no programs.
version=6.6
sha256=355b4cbbed880b0381a04c46617b7656e362585d52e9cf84a67e2009b749ff11

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")

bramble_lib_stamp ncurses
sh "$dir/build.sh" "$work" "$tool"
sysroot=$work/ncursesw-$version
[ -f "$sysroot/lib/libncursesw.a" ] || { echo "!! ncurses built no library" >&2; exit 1; }
eval "$(bramble_tool)"
bramble_lib_start ncurses "$version"
mkdir -p "$stage/usr/lib" "$stage/usr/include/ncursesw" "$stage/usr/lib/pkgconfig"
for a in libncursesw.a libpanelw.a; do
    cp "$sysroot/lib/$a" "$stage/usr/lib/" || { echo "!! $a is missing" >&2; exit 1; }
done
# The names programs ask for besides the one the library actually carries.
ln -sf libncursesw.a "$stage/usr/lib/libncurses.a"
ln -sf libncursesw.a "$stage/usr/lib/libtinfo.a"
ln -sf libpanelw.a "$stage/usr/lib/libpanel.a"
cp "$sysroot"/include/ncursesw/*.h "$stage/usr/include/ncursesw/"
for h in curses.h ncurses.h ncurses_dll.h panel.h term.h termcap.h unctrl.h; do
    if [ -f "$sysroot/include/ncursesw/$h" ]; then
        ln -sf "ncursesw/$h" "$stage/usr/include/$h"
    fi
done
cat > "$stage/usr/lib/pkgconfig/ncursesw.pc" <<PC
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include/ncursesw

Name: ncursesw
Description: ncurses wide-character library, static
Version: $version
Libs: -L\${libdir} -lncursesw -lm
Libs.private: -lm -ltinfow
Cflags: -I\${includedir}
PC
cat > "$stage/usr/lib/pkgconfig/panelw.pc" <<PC
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib

Name: panelw
Description: ncurses panel library, static
Version: $version
Requires: ncursesw
Libs: -L\${libdir} -lpanelw
PC
bramble_lib_finish "$dir/COPYING"
