#!/bin/sh
# GNU tar as a Bramble app, GPL-3 like the kernel. `bramble-app env` supplies CC, AR and RANLIB:
# the archiver has to be zig's, because the macOS one reads the ELF objects it is handed, warns, and
# writes an empty archive, which appears later as a wall of undefined symbols.
#
#   sh build.sh <work-dir> <tool-wrapper-dir> <pack> <out-dir>

set -eu

version=1.35
sha256=4d62ff37342ec7aed748535323930c7cf94acf71c3591882b26a7ea50f3edc16
url=https://ftp.gnu.org/gnu/tar/tar-${version}.tar.xz

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
src=$work/tar-$version
tar_bin=$src/src/tar
bramble_stamp "$work" tar "$0" "$out/tar.app"

bramble_fetch "$work" "tar-$version.tar.xz" "$sha256" "$url"
eval "$(bramble_tool)"
cd "$src"

# The binaries come out with debug info because zig cc asks for it; stripping at the link is the one
# flag that works everywhere, since zig has no objcopy for a static PIE.
LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)"
export LDFLAGS

# Compression comes from forking an external filter, picked by the archive suffix: tar links no
# library, so `tar czf` wants gzip.app installed beside it and there is nothing here to configure.
# No --disable-shared either, since tar is not libtoolised and the binary ends up static anyway.
# rmt and the restore scripts stay unbuilt, which is what leaving --enable-backup-scripts alone does.
./configure --host=$PORT_HOST --prefix=/usr \
    --disable-nls --disable-acl --without-xattrs --without-posix-acls \
    --without-selinux --disable-gcc-warnings >configure.log 2>&1 \
    || { tail -30 configure.log; exit 1; }

# The whole tree, not just src: the gnulib headers tar includes are generated in gnu/ and lib/, and
# MAKEINFO=missing stops it regenerating a man page the tarball already ships.
make -j4 MAKEINFO=missing >make.log 2>&1 || { tail -40 make.log; exit 1; }
file "$tar_bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! tar is not an $PORT_ARCH binary" >&2; exit 1; }
# `shell` because a filter is how GNU tar does compression: `tar -z` starts a shell to run gzip, so
# the app has to be allowed to start programs at all, the same way dropbear's is.
"$pack" "$tar_bin" "$out/tar.app" --name tar --version "$version" \
    --permissions home,drives,shell --launchpad no --stack 4M
echo "$version" > "$out/tar.version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
