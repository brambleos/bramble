#!/bin/sh
set -eu
version=3.15.3
sha256=56662f9aa410e0477977b21dcda5f81884e5e0083c915e7259d2f4ccde4fb1a8
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
libs=$(bramble_abs "$5")
bramble_lib_stamp python3
build_python=$(command -v python3.15 || true)
[ -n "$build_python" ] || { echo "!! the cross build needs python3.15 on the host" >&2; exit 1; }
rm -rf "$work/Python-$version"
bramble_fetch "$work" "Python-$version.tar.xz" "$sha256" \
    "https://www.python.org/ftp/python/$version/Python-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start python3 "$version"
PKG_CONFIG_LIBDIR=$libs/usr/lib/pkgconfig
PKG_CONFIG_SYSROOT_DIR=$libs
CPPFLAGS="-I$libs/usr/include"
LDFLAGS="-L$libs/usr/lib"
CFLAGS="$CFLAGS -Wno-date-time"
cd "$work/Python-$version"
MODULE_BUILDTYPE=static bramble_lib_configure --build="$(sh config.guess)" --with-build-python="$build_python" \
    --without-ensurepip --disable-test-modules --without-mimalloc --with-system-expat --without-readline \
    --without-static-libpython \
    ac_cv_file__dev_ptmx=no ac_cv_file__dev_ptc=no ac_cv_buggy_getaddrinfo=no ac_cv_func_pthread_getattr_np=no \
    ac_cv_func_epoll=no ac_cv_func_epoll_create=no ac_cv_func_epoll_create1=no \
    py_cv_module__ctypes=n/a py_cv_module__curses=n/a py_cv_module__curses_panel=n/a py_cv_module__dbm=n/a \
    py_cv_module__gdbm=n/a py_cv_module_readline=n/a py_cv_module__tkinter=n/a \
    py_cv_module__uuid=n/a py_cv_module__bz2=n/a py_cv_module__lzma=n/a py_cv_module__zstd=n/a \
    py_cv_module__scproxy=n/a py_cv_module_syslog=n/a
lib=$stage/usr/lib/python3.15
for m in zlib pyexpat _elementtree _json _posixsubprocess select math _struct binascii _sha2 _datetime; do
    grep -q "^$m " Modules/Setup.stdlib Modules/Setup.bootstrap 2>/dev/null || { echo "!! $m was not built in" >&2; exit 1; }
done
rm -rf "$lib/test" "$lib/idlelib" "$lib/tkinter" "$lib/turtledemo" "$lib/turtle.py" "$lib/ensurepip" "$lib/pydoc_data" \
    "$lib/ctypes" "$lib/curses" "$lib/dbm" "$lib/venv" "$lib/lib-dynload" "$lib/site-packages" \
    "$lib"/config-3.15* "$stage/usr/bin/idle3"* "$stage/usr/bin/pydoc3"* "$stage/usr/bin/python3-config" "$stage/usr/bin/python3.15-config"
find "$lib" -name __pycache__ -type d -prune -exec rm -rf {} +
mkdir -p "$lib/lib-dynload"
: > "$lib/lib-dynload/.keep"
find "$lib" -type d \( -name tests -o -name test \) -prune -exec rm -rf {} +
for f in "$lib"/_sysconfigdata_*.py "$lib"/_sysconfig_vars_*.json; do
    sed -e "s|$work/.bramble/bin/||g" -e "s|$libs||g" -e "s|$work/Python-$version|/usr/src/Python-$version|g" \
        -e 's|"userbase": "[^"]*"|"userbase": "/root/.local"|' "$f" > "$f.new"
    mv "$f.new" "$f"
done
rm -f "$stage/usr/bin/python3"
# Packed as a program of its own, as Node and Git are: a bare one may not open network sockets.
"$(bramble_strip)" --strip-all -o "$stage/usr/bin/.python3.tmp" "$stage/usr/bin/python3.15"
"$pack" "$stage/usr/bin/.python3.tmp" "$stage/usr/bin/python3" --name python3 --version "$version" \
    --permissions home,drives,network,shell --launchpad no --stack 8M > /dev/null
rm -f "$stage/usr/bin/.python3.tmp" "$stage/usr/bin/python3.15"
chmod 755 "$stage/usr/bin/python3"
for l in expat zlib; do
    mkdir -p "$stage/usr/share/licenses/python3/$l"
    cp "$libs/usr/share/licenses/$l/"* "$stage/usr/share/licenses/python3/$l/"
done
bramble_tool_finish LICENSE
