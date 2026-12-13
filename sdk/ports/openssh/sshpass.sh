#!/bin/sh
set -eu

version=1.10
sha256=ad1106c203cbb56185ca3bad8c6ccafca3b4064696194da879f81c8d7bdfeeda

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/sshpass-$version
stage=$work/stage/sshpass
bramble_stamp "$work" sshpass "$dir/sshpass.sh" "$out/sshpass.pkg"

rm -rf "$src"
bramble_fetch "$work" "sshpass-$version.tar.gz" "$sha256" \
    "https://downloads.sourceforge.net/project/sshpass/sshpass/$version/sshpass-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr ac_cv_func_malloc_0_nonnull=yes \
    CFLAGS="-O2 -g0" LDFLAGS=-static >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make sshpass >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/sshpass" "$stage" sshpass "$version" home,drives,network,shell
mkdir -p "$stage/usr/share/licenses/sshpass"
bramble_man "$stage" "$src/sshpass.1"
cp "$src/COPYING" "$stage/usr/share/licenses/sshpass/COPYING"
printf 'sshpass %s: GPL-2.0-or-later, COPYING; source: sshpass-%s.tar.gz from sourceforge.net/projects/sshpass, sha256 %s\n' \
    "$version" "$version" "$sha256" > "$stage/usr/share/licenses/sshpass/SOURCE"
bramble_net_package "$stage" "$out" sshpass "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
