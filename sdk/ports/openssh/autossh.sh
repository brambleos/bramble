#!/bin/sh
set -eu

version=1.4g
pkgversion=1.4.7
sha256=5fc3cee3361ca1615af862364c480593171d0c54ec156de79fc421e31ae21277

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/autossh-$version
stage=$work/stage/autossh
bramble_stamp "$work" autossh "$dir/autossh.sh" "$out/autossh.pkg"

rm -rf "$src"
bramble_fetch "$work" "autossh-$version.tgz" "$sha256" \
    "https://www.harding.motd.ca/autossh/autossh-$version.tgz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
# This autoconf 2.59 configure silently drops the --with-ssh action (it only honours the
# $ssh variable), so the target's ssh path is given through it; a value that no host has
# in its PATH cannot be found by the search that follows.
ssh=/usr/bin/ssh ./configure --host=$PORT_HOST --prefix=/usr --with-ssh=/usr/bin/ssh \
    ac_cv_func_malloc_0_nonnull=yes ac_cv_func_realloc_0_nonnull=yes \
    CFLAGS="-O2 -g0 -DHAVE___PROGNAME" LDFLAGS=-static >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make autossh >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/autossh" "$stage" autossh "$pkgversion" home,drives,network,shell
mkdir -p "$stage/usr/share/licenses/autossh"
bramble_man "$stage" "$src/autossh.1"
sed -n '7,22p' "$src/autossh.c" | sed 's/^ \* \{0,1\}//; s/^ \*$//' > "$stage/usr/share/licenses/autossh/LICENSE"
printf 'autossh %s: BSD-style (Carson Harding), LICENSE; source: autossh-%s.tgz from harding.motd.ca, sha256 %s\n' \
    "$version" "$version" "$sha256" > "$stage/usr/share/licenses/autossh/SOURCE"
bramble_net_package "$stage" "$out" autossh "$pkgversion" openssh
echo "$bramble_new_stamp" > "$bramble_stamp_file"
