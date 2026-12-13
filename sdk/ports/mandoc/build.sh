#!/bin/sh
set -eu

version=1.14.6
sha256=8bf0d570f01e70a6e124884088870cbed7537f36328d512909eb10cd53179d9c
zlib_version=1.4

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
script=$dir/build.sh

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/mandoc-$version
host=$work/mandoc-host
bin=$src/mandoc
libz=$work/libz-$zlib_version
pages="man.1 apropos.1 mandoc.1 makewhatis.8 man.conf.5 mandoc.db.5 man.7 mdoc.7 roff.7 eqn.7 tbl.7 mandoc_char.7"

pack_all() {
    for name in man apropos whatis makewhatis mandoc; do
        "$pack" "$bin" "$out/$name.app" --name "$name" --version "$version" \
            --permissions home,drives,shell --launchpad no --stack 1M
        echo "$version" > "$out/$name.version"
    done
}

if bramble_current "$work" mandoc "$script" "$bin" "$host/makewhatis" "$work/usr/share/man/man1/man.1"; then
    pack_all
    exit 0
fi

if [ ! -f "$libz/lib/libz.a" ]; then
    sh "$dir/../zlib/build.sh" "$work" "$tool" "$pack" "$out"
fi
rm -rf "$src" "$host"
bramble_fetch "$work" "mandoc-$version.tar.gz" "$sha256" \
    "https://mandoc.bsd.lv/snapshots/mandoc-$version.tar.gz"
cp -R "$src" "$host"

cd "$host"
env -u CC -u CFLAGS -u LDFLAGS ./configure >configure.log 2>&1 || { tail -20 configure.log; exit 1; }
make mandoc >make.log 2>&1 || { tail -30 make.log; exit 1; }
ln -sf mandoc makewhatis

cd "$work"
eval "$(bramble_tool)"
cd "$src"
cat > configure.local <<EOF
CC="$CC"
AR="$AR"
CFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -I$libz/include"
LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$libz/lib")"
STATIC=-static
OSENUM=MANDOC_OS_OTHER
OSNAME=Bramble
PREFIX=/usr
MANDIR=/usr/share/man
MANPATH_BASE=/usr/share/man
MANPATH_DEFAULT=/usr/share/man
UTF8_LOCALE=C.UTF-8
BINM_PAGER='less -s -d -Ps?e(END).'
HAVE_LESS_T=1
HAVE_WFLAG=1
NEED_GNU_SOURCE=1
HAVE_ATTRIBUTE=1
HAVE_CMSG=1
HAVE_DIRENT_NAMLEN=0
HAVE_ENDIAN=1
HAVE_SYS_ENDIAN=0
HAVE_EFTYPE=0
HAVE_ERR=1
HAVE_FTS=0
HAVE_GETLINE=1
HAVE_GETSUBOPT=1
HAVE_ISBLANK=1
HAVE_MKDTEMP=1
HAVE_MKSTEMPS=1
HAVE_NANOSLEEP=1
HAVE_NTOHL=1
HAVE_O_DIRECTORY=1
HAVE_OHASH=0
HAVE_PATH_MAX=1
HAVE_PLEDGE=0
HAVE_PROGNAME=0
HAVE_REALLOCARRAY=1
HAVE_RECALLOCARRAY=0
HAVE_RECVMSG=1
HAVE_REWB_BSD=0
HAVE_REWB_SYSV=0
HAVE_SANDBOX_INIT=0
HAVE_STRCASESTR=1
HAVE_STRINGLIST=0
HAVE_STRLCAT=1
HAVE_STRLCPY=1
HAVE_STRNDUP=1
HAVE_STRPTIME=1
HAVE_STRSEP=1
HAVE_STRTONUM=0
HAVE_VASPRINTF=1
HAVE_WCHAR=1
EOF
./configure >configure.log 2>&1 || { tail -20 configure.log; exit 1; }
make mandoc >make.log 2>&1 || { tail -30 make.log; exit 1; }
file "$bin" | grep -q "$PORT_FILE_ARCH" || { echo "!! mandoc is not an $PORT_ARCH binary" >&2; exit 1; }

for p in $pages; do
    bramble_man "$work" "$src/$p"
done
bramble_man_alias "$work" apropos.1 whatis
pack_all
bramble_built "$work" mandoc "$script"
