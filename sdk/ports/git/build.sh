#!/bin/sh
set -eu

version=2.56.1
sha256=f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f
man_sha256=6ea093f15745a9ac85fe1b1d4fe488413d54e68d0fcb10bab62f047f362cf6de
zlib_version=1.4

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/git-$version
libz=$work/libz-$zlib_version
links=$work/usr/libexec/git-core
templates=$work/usr/share/git-core/templates
man=$work/usr/share/man

pack_git() {
    "$pack" "$src/git" "$out/git.app" --name git --version "$version" --permissions home,drives,network,shell --launchpad no --stack 4M
    echo "$version" > "$out/git.version"
}

stamp=$(cat "$0" "$dir/../compat/shcwd.c" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/git.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/git" ] && [ -L "$links/git" ] && [ -d "$templates" ] && [ -f "$man/man1/git.1.gz" ]; then
    pack_git
    exit 0
fi
rm -f "$work/git.built"
if [ ! -f "$libz/lib/libz.a" ]; then
    sh "$dir/../zlib/build.sh" "$work" "$tool" "$pack" "$out"
fi
rm -rf "$src" "$links" "$templates"
bramble_fetch "$work" "git-$version.tar.xz" "$sha256" \
    "https://mirrors.edge.kernel.org/pub/software/scm/git/git-$version.tar.xz" \
    "https://www.kernel.org/pub/software/scm/git/git-$version.tar.xz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
"$CC" -O2 -c "$dir/../compat/shcwd.c" -o "$work/compat-shcwd.o"
cd "$src"
make -j8 git prefix=/usr gitexecdir=/usr/libexec/git-core CC="$CC" AR="$AR" \
    uname_S=Linux uname_M=$PORT_CPU uname_O=GNU/Linux uname_R=6.1 uname_P=unknown uname_V=1 \
    NO_RUST=1 NO_PERL=1 NO_PYTHON=1 NO_TCLTK=1 NO_GETTEXT=1 NO_CURL=1 NO_EXPAT=1 NO_OPENSSL=1 NO_ICONV=1 \
    NO_MMAP=1 NO_UNIX_SOCKETS=1 NO_REGEX=NeedsStartEnd HAVE_SYNC_FILE_RANGE= NO_INSTALL_HARDLINKS=1 \
    DEFAULT_PAGER=cat DEFAULT_EDITOR=vim SHELL_PATH=/bin/sh ZLIB_PATH="$libz" \
    CFLAGS="$(bramble_cflags -O2)" LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all $work/compat-shcwd.o")" >make.log 2>&1 || { tail -40 make.log; exit 1; }
file git | grep -q "$PORT_FILE_ARCH" || { echo "!! git is not an $PORT_ARCH binary" >&2; exit 1; }
make -C templates SHELL_PATH=/bin/sh >>make.log 2>&1 || { tail -20 make.log; exit 1; }
mkdir -p "$templates"
cp -R templates/blt/. "$templates/"
mkdir -p "$links"
for name in git git-upload-pack git-receive-pack git-upload-archive; do
    ln -s /Applications/git.app "$links/$name"
done
rm -rf "$work/man1" "$work/man5" "$work/man7"
rm -f "$man"/man[157]/git*.[157].gz "$man/man1/scalar.1.gz"
bramble_fetch "$work" "git-manpages-$version.tar.xz" "$man_sha256" \
    "https://mirrors.edge.kernel.org/pub/software/scm/git/git-manpages-$version.tar.xz" \
    "https://www.kernel.org/pub/software/scm/git/git-manpages-$version.tar.xz"
for d in man1 man5 man7; do
    mkdir -p "$man/$d"
    for p in "$work/$d"/*; do
        gzip -9nc "$p" > "$man/$d/${p##*/}.gz"
    done
    rm -rf "$work/$d"
done
pack_git
echo "$stamp" > "$work/git.built"
