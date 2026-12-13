#!/bin/sh
# GNU gzip as a Bramble app, and the reason the tar port does not stand alone: GNU tar links no
# compression library at all, it forks an external filter picked by the archive suffix, so `tar czf`
# needs a gzip on PATH. GPL-3 like tar; libz comes from the zlib port, statically linked in.
#
#   sh build.sh <work-dir> <tool-wrapper-dir> <pack> <out-dir>

set -eu

version=1.15
sha256=9aa0cc780dec156b8282844833b342ab7cb08c25d2cd9a1869cdd0df31deff48
zlib_version=1.4

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
src=$work/gzip-$version
gzip_bin=$src/gzip
libz=$work/libz-$zlib_version
bramble_stamp "$work" gzip "$0" "$out/gzip.app"

if [ ! -f "$libz/lib/libz.a" ]; then
    sh "$dir/../zlib/build.sh" "$work" "$tool" "$pack" "$out"
fi

# The .xz tarball is what GNU signs and posts; the .gz beside it is the same tree. gzip has no po/
# directory at all, so there is no --disable-nls to pass and it would error out if there were.
bramble_fetch "$work" "gzip-$version.tar.xz" "$sha256" \
    "https://ftp.gnu.org/gnu/gzip/gzip-$version.tar.xz"
eval "$(bramble_tool)"
cd "$src"

./configure --host=$PORT_HOST --prefix=/usr \
    CPPFLAGS="-I$libz/include" LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$libz/lib")" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }

# gzip.h defines a macro called `head`, which musl's signal.h needs as a struct member.
# The collision is a syntax error inside a system header, and it only appears once gzip.h has been
# reached, so the fix is to make signal.h get parsed first: a one-line prelude forced in with
# -include. It goes on the make command line, not the configure one, because the prelude includes
# config.h, which configure is about to generate, and because the flag has to carry no space -
# autoconf pastes CPPFLAGS into generated command lines, where a separate word would not survive.
printf '#include "config.h"\n#include <signal.h>\n' > prelude.h
make -j4 CPPFLAGS="-include$src/prelude.h -I$libz/include" >make.log 2>&1 \
    || { tail -40 make.log; exit 1; }
file "$gzip_bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! gzip is not an $PORT_ARCH binary" >&2; exit 1; }

# One binary, several names: gzip dispatches on argv[0], and Bramble resolves `gunzip` by looking for
# gunzip.app, so the flags have to be used instead (gzip -d, gzip -dc). That is documented in
# sdk/packages.txt rather than faked by packing the same binary under three names.
"$pack" "$gzip_bin" "$out/gzip.app" --name gzip --version "$version" \
    --permissions home,drives --launchpad no --stack 4M
echo "$version" > "$out/gzip.version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
