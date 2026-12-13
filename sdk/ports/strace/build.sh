#!/bin/sh
set -eu

version=7.3

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/strace-$version

pack_strace() {
    mkdir -p "$work/usr/share/man/man1"
    cp "$src/doc/strace.1" "$work/usr/share/man/man1/strace.1"
    "$pack" "$src/src/strace" "$out/strace.app" --name strace --version "$version" --permissions home,drives,shell --launchpad no --stack 4M
    echo "$version" > "$out/strace.version"
}

stamp=$(cat "$0" "$dir/sources" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/strace.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/src/strace" ]; then
    pack_strace
    exit 0
fi
rm -f "$work/strace.built"
rm -rf "$src"
while read -r sum file url; do
    bramble_fetch "$work" "$file" "$sum" "$url"
done < "$dir/sources"
build=$(sh "$src/build-aux/config.guess")
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
rm -rf "$work/strace-uapi"
cp -R "$src/bundled/linux" "$work/strace-uapi"
cd "$src"
sed -i.orig 's|^\t\tpost_attach_sigstop = 0; /\* this sets use_seize to 1 \*/$|\t\tdebug_msg("PTRACE_SEIZE works, but Bramble has no stop signals yet, so strace attaches with PTRACE_ATTACH");|' src/strace.c
grep -q 'Bramble has no stop signals yet' src/strace.c || { echo "!! could not switch strace to PTRACE_ATTACH" >&2; exit 1; }
./configure --host=$PORT_HOST --build="$build" --prefix=/usr \
    --enable-mpers=no --disable-gcc-Werror --without-libunwind --without-libdw --without-libiberty \
    CPPFLAGS="-I$work/strace-uapi/arch/$PORT_CPU/include/uapi -I$work/strace-uapi/include/uapi" LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)" >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
file src/strace | grep -q "$PORT_FILE_ARCH" || { echo "!! strace is not an $PORT_ARCH binary" >&2; exit 1; }
pack_strace
echo "$stamp" > "$work/strace.built"
