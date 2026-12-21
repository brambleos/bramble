#!/bin/sh
set -eu

version=0.8.15
sha256=44e2bab43dfe2c171743297631ce558c6d9ed38b87a66fd751cef617574b375e

files=home,drives
# The whole file system, under the owner's own rights: a tool that runs other programs, and the
# two an administrator uses outside their home folder.
shell=home,drives,shell
tools="
sed:$files
xargs:$shell
diff:$files
patch:$files
strings:$files
split:$files
truncate:$files
mktemp:$files
install:$files
cpio:$files
dd:$files
chown:$shell
chgrp:$shell
sha1sum:$files
dos2unix:$files
unix2dos:$files
fmt:$files
tsort:$files
uuencode:$files
uudecode:$files
base32:$files
link:$files
unlink:$files
iconv:$files
getconf:
uuidgen:
kill:
time:$shell
timeout:$shell
watch:$shell
nohup:$shell
setsid:$shell
mkfifo:$files
nice:$shell
netcat=nc:$files,network
"

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/toybox-$version
bins=$src/bramble-out

toy() {
    echo "${1%%[=:]*}"
}

app() {
    case $1 in
        *=*) _a=${1#*=}; echo "${_a%%:*}" ;;
        *) toy "$1" ;;
    esac
}

# Commands of the kernel now; one left here by an earlier build would be found first.
gone="pgrep pkill killall"

pack_all() {
    for t in $gone; do
        rm -f "$out/$t.app" "$out/$t.version"
    done
    for t in $tools; do
        "$pack" "$bins/$(toy "$t")" "$out/$(app "$t").app" --name "$(app "$t")" --version "$version" \
            --permissions "${t##*:}" --launchpad no --stack 1M
        echo "$version" > "$out/$(app "$t").version"
    done
}

wanted() {
    for t in $tools; do
        echo "$bins/$(toy "$t")"
    done
}

if bramble_current "$work" toybox "$script" $(wanted); then
    pack_all
    exit 0
fi

rm -rf "$src"
bramble_fetch "$work" "toybox-$version.tar.gz" "$sha256" \
    "https://landley.net/toybox/downloads/toybox-$version.tar.gz"
cd "$src"
sed 's/^  xpclose_both(TT.pid, TT.fds);$/  TT.rc = xpclose_both(TT.pid, TT.fds);/' toys/other/timeout.c > timeout.c.new
grep -q 'TT.rc = xpclose_both' timeout.c.new || { echo "!! toybox: timeout.c no longer has the line this port changes" >&2; exit 1; }
mv timeout.c.new toys/other/timeout.c
sh scripts/prereq/build.sh >prereq.log 2>&1 || { tail -20 prereq.log; exit 1; }
mkdir -p prereq "$bins"
cp toybox-prereq prereq/toybox
for i in $(prereq/toybox); do
    ln -sf toybox "prereq/$i"
done

cd "$work"
eval "$(bramble_tool)"
cd "$src"
PATH=$src/prereq:$PATH
HOSTCC=$(PATH=/usr/bin:/bin command -v cc)
LDOPTIMIZE=-Wl,--gc-sections
LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)"
NOSTRIP=1
CPUS=4
PREFIX=$bins/
cat > bramble-prelude.h <<'PRELUDE'
#include <sys/syscall.h>
#include <unistd.h>
PRELUDE
OPTIMIZE="-Os -ffunction-sections -fdata-sections -fno-asynchronous-unwind-tables -fno-strict-aliasing -include $src/bramble-prelude.h"
export PATH HOSTCC LDOPTIMIZE LDFLAGS NOSTRIP CPUS PREFIX OPTIMIZE
make defconfig >config.log 2>&1 || { tail -20 config.log; exit 1; }
bash scripts/single.sh $(for t in $tools; do toy "$t"; done) >make.log 2>&1 || { tail -40 make.log; exit 1; }
for t in $tools; do
    file "$bins/$(toy "$t")" | grep -q "$PORT_FILE_ARCH" || { echo "!! toybox $(toy "$t") is not an $PORT_ARCH binary" >&2; exit 1; }
done
pack_all
bramble_built "$work" toybox "$script"
