#!/bin/sh
set -eu

version=5.9.2
sha256=36fa734374b44783582cec09bcd67822e2f992c779ec1624ab5596df078d2f81
curses_version=6.6
skip_modules="zsh/newuser zsh/example zsh/db/gdbm zsh/pcre zsh/cap zsh/attr"
skip_completion="AIX BSD Cygwin Darwin Debian Mandriva openSUSE Redhat Solaris X"

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/zsh-$version
stage=$work/zsh-stage
sysroot=$work/ncursesw-$curses_version
usr=$work/usr
share=$usr/share/zsh
man=$usr/share/man/man1
bramble_stamp "$work" zsh "$0" "$usr/bin/zsh" "$share/$version/functions/compinit" "$man/zsh.1" "$usr/share/licenses/zsh/LICENCE"
sh "$dir/../ncurses/build.sh" "$work" "$tool" "$pack" "$out"
rm -rf "$src" "$stage" "$usr/bin/zsh" "$share" "$man"/zsh*.1 "$usr/share/licenses/zsh"
bramble_fetch "$work" "zsh-$version.tar.xz" "$sha256" \
    "https://www.zsh.org/pub/zsh-$version.tar.xz" \
    "https://downloads.sourceforge.net/project/zsh/zsh/$version/zsh-$version.tar.xz"
build=$(sh "$src/config.guess")
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$src"
awk '
    /^    if \(\(fd = gettempfile\(NULL, 1, &s\)\) < 0\)$/ {
        print "    if (len <= 32768) {"
        print "\tint here[2];"
        print "\tif (pipe(here) == 0) {"
        print "\t    write_loop(here[1], t, len);"
        print "\t    close(here[1]);"
        print "\t    return here[0];"
        print "\t}"
        print "    }"
    }
    { print }
' Src/exec.c > exec.c.new
grep -q "return here\[0\];" exec.c.new || { echo "!! zsh: the here-document code moved" >&2; exit 1; }
mv exec.c.new Src/exec.c
zsh_cv_long_is_64_bit=yes zsh_cv_off_t_is_64_bit=yes zsh_cv_ino_t_is_64_bit=yes zsh_cv_printf_has_lld=yes \
zsh_cv_func_realpath_accepts_null=yes zsh_cv_func_tgetent_accepts_null=yes zsh_cv_func_tgetent_zero_success=no \
zsh_cv_rlim_t_is_longer=no zsh_cv_rlim_t_is_quad_t=no zsh_cv_type_rlim_t_is_unsigned=yes \
zsh_cv_sys_path_dev_fd=no zsh_cv_use_getcwd=yes zsh_cv_getcwd_malloc=yes zsh_cv_sys_fifo=yes zsh_cv_sys_lseek=yes \
zsh_cv_sys_link=yes zsh_cv_sys_elf=yes zsh_cv_c_broken_wcwidth=no zsh_cv_c_broken_isprint=no \
ac_cv_have_dev_ptmx=yes zsh_cv_sys_superroot=no \
./configure --host=$PORT_HOST --build="$build" --prefix=/usr --sysconfdir=/etc --enable-etcdir=/etc \
    --disable-dynamic --disable-gdbm --disable-pcre --disable-cap --enable-multibyte --with-tcsetpgrp \
    --with-term-lib="ncursesw" --enable-readnullcmd=less --disable-restricted-r \
    CPPFLAGS="-I$sysroot/include/ncursesw -I$sysroot/include" LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$sysroot/lib")" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
awk -v skip=" $skip_modules " '
    /^name=/ {
        split($1, n, "=")
        if (index(skip, " " n[2] " ")) sub(/link=[a-z]*/, "link=no")
        else sub(/link=(dynamic|no)/, "link=static")
    }
    { print }
' config.modules > config.modules.bramble
mv config.modules.bramble config.modules
grep -q 'name=zsh/zle .*link=static' config.modules || { echo "!! zle is not linked into zsh" >&2; exit 1; }
make -j8 prep >make.log 2>&1 || { tail -40 make.log; exit 1; }
make -j8 -C Src >>make.log 2>&1 || { tail -40 make.log; exit 1; }
file Src/zsh | grep -q "$PORT_FILE_ARCH" || { echo "!! zsh is not an $PORT_ARCH binary" >&2; exit 1; }
make install.fns DESTDIR="$stage" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
fns=$stage/usr/share/zsh/$version/functions
[ -f "$fns/compinit" ] || { echo "!! the zsh function library was not installed" >&2; exit 1; }
for d in $skip_completion; do
    for f in "$src"/Completion/"$d"/*/_*; do
        rm -f "$fns/${f##*/}"
    done
done
grep -lE "General Public License as published|released under the GPL" "$fns"/* | while read -r f; do rm -f "$f"; done
mkdir -p "$usr/bin" "$share/site-functions" "$man" "$usr/share/licenses/zsh"
cp Src/zsh "$usr/bin/zsh"
cp Doc/zsh*.1 "$man/"
cp -R "$stage/usr/share/zsh/$version" "$share/"
cp LICENCE "$usr/share/licenses/zsh/LICENCE"
cp "$dir/../ncurses/COPYING" "$usr/share/licenses/zsh/COPYING.ncurses"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
echo "built zsh $version into $usr"
