#!/bin/sh
set -eu

version=9.2
sha256=3481983a2b36e71b7f887bf8590e9a4b50c820826c7bedb95155d0ca71fe385d
curses_version=6.6
syntax="asm autodoc awk c cmake conf cpp crontab css ctrlh diff dosini dot doxygen dtd erlang fstab git gitcommit
gitconfig gitrebase go help html java javascript json lex lua make man manual markdown nosyntax passwd perl pod
python python2 readline ruby rust scheme sed sh sql sqloracle sshconfig syncolor synload syntax tcl tex tmux toml
typescript vb vim xml yacc yaml zsh"

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/vim92
sysroot=$work/ncursesw-$curses_version
runtime=$work/usr/share/vim/vim92

pack_vim() {
    "$pack" "$src/src/vim" "$out/vim.app" --name vim --version "$version" --permissions home,drives,shell --launchpad no --stack 4M
    echo "$version" > "$out/vim.version"
}

stamp=$(cat "$0" "$dir/../compat/timer.c" "$dir/../compat/shcwd.c" "$dir/../ncurses/build.sh" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/vim.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/src/vim" ] && [ -f "$runtime/defaults.vim" ] && [ -f "$work/usr/share/vim/vimrc" ] && [ -f "$work/usr/share/man/man1/vim.1" ]; then
    pack_vim
    exit 0
fi
rm -f "$work/vim.built"
sh "$dir/../ncurses/build.sh" "$work" "$tool" "$pack" "$out"
rm -rf "$src" "$work/usr/share/vim"
bramble_fetch "$work" "vim-$version.tar.bz2" "$sha256" "https://www.vim.org/downloads/vim-$version.tar.bz2"
build=$(sh "$work/ncurses-cross-$curses_version/config.guess")
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
"$CC" -O2 -c "$dir/../compat/timer.c" -o "$work/compat-timer.o"
"$CC" -O2 -c "$dir/../compat/shcwd.c" -o "$work/compat-shcwd.o"

cd "$src/src"
vim_cv_toupper_broken=no vim_cv_terminfo=yes vim_cv_tgetent=zero vim_cv_getcwd_broken=no \
vim_cv_stat_ignores_slash=no vim_cv_memmove_handles_overlap=yes vim_cv_bcopy_handles_overlap=yes \
vim_cv_memcpy_handles_overlap=no vim_cv_timer_create=yes vim_cv_timer_create_works=yes \
vim_cv_uname_output=Linux vim_cv_uname_r_output=6.1 vim_cv_uname_m_output=$PORT_CPU vim_cv_ipv=yes \
./configure --host=$PORT_HOST --build="$build" --prefix=/usr \
    --with-features=normal --enable-gui=no --without-x --without-wayland --disable-darwin \
    --disable-netbeans --disable-channel --disable-terminal --disable-xsmp --disable-xsmp-interact \
    --disable-gpm --disable-sysmouse --disable-nls --disable-acl --disable-selinux --disable-smack --disable-xattr \
    --disable-canberra --disable-libsodium --without-local-dir --enable-multibyte \
    --with-tlib=ncursesw --with-compiledby=Bramble \
    CPPFLAGS="-I$sysroot/include" LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$sysroot/lib")" LIBS="$work/compat-timer.o $work/compat-shcwd.o" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
grep -q '^#define HAVE_TIMER_CREATE' auto/config.h || { echo "!! vim was configured without timer_create" >&2; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
file vim | grep -q "$PORT_FILE_ARCH" || { echo "!! vim is not an $PORT_ARCH binary" >&2; exit 1; }

mkdir -p "$runtime/syntax" "$runtime/plugin"
cd "$src/runtime"
cp defaults.vim filetype.vim ftoff.vim ftplugin.vim ftplugof.vim indent.vim indoff.vim scripts.vim optwin.vim "$runtime/"
cp -R autoload colors ftplugin import indent "$runtime/"
cp plugin/matchparen.vim plugin/gzip.vim plugin/manpager.vim "$runtime/plugin/"
cp -R syntax/shared "$runtime/syntax/"
for s in $syntax; do
    cp "syntax/$s.vim" "$runtime/syntax/"
done
cp "$src/LICENSE" "$src/README.txt" "$runtime/"
cat > "$work/usr/share/vim/vimrc" <<'EOF'
set nocompatible
set noshelltemp
set shellredir=>%s
set shellpipe=\|\ tee
EOF
bramble_man "$work" "$src/runtime/doc/vim.1"
pack_vim
echo "$stamp" > "$work/vim.built"
