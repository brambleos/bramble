#!/bin/sh
set -eu
version=3.0.24
sha256=e7cab503d1d7d5849b89d2cf0e1ee60d0ef6d012407791b644b9cfc0cc225fdf
wayland_version=1.26.0
wayland_sha256=64176eaa46e4969903e286f8e5ef8331affc17fdf03ac9b58381d2b23162b7a3
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../wayland/scanner.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
deps=$(bramble_abs "$5")
gcc_usr=$(bramble_abs "${BRAMBLE_GCC:-$dir/../../../build/gcc/out/usr}")
[ -f "$gcc_usr/include/c++/16.2.0/string" ] || { echo "!! vlc's C++ modules use Bramble's libstdc++; run make devtools first" >&2; exit 1; }
src=$work/vlc-$version
for l in libavcodec libass libmatroska taglib libdvbpsi freetype2 harfbuzz wayland-client wayland-protocols xkbcommon; do
    [ -f "$deps/usr/lib/pkgconfig/$l.pc" ] || { echo "!! vlc needs $l in $deps; unpack the media and library packages there first" >&2; exit 1; }
done
options="--disable-shared --enable-static --disable-vlc --disable-nls --disable-rpath \
    --disable-dbus --disable-qt --disable-skins2 --disable-xcb --enable-wayland --enable-oss --disable-alsa \
    --disable-pulse --disable-jack --disable-libgcrypt --disable-update-check --disable-lua \
    --disable-addonmanagermodules --disable-archive --disable-chromecast --disable-mtp \
    --disable-upnp --disable-microdns --disable-avahi --disable-secret --disable-kwallet --disable-notify \
    --disable-udev --disable-v4l2 --disable-smbclient --disable-dsm --disable-nfs --disable-sftp \
    --disable-vnc --disable-freerdp --disable-dc1394 --disable-dv1394 --disable-linsys --disable-decklink \
    --disable-bluray --disable-opencv --disable-gles2 --disable-vdpau --disable-libva --disable-srt \
    --disable-goom --disable-projectm --disable-vsxu --disable-caca --disable-svg --disable-svgdec \
    --disable-fluidsynth --disable-zvbi --disable-aribsub --disable-aribb25 --disable-kate --disable-tiger \
    --disable-crystalhd --disable-mfx --disable-omxil --disable-mmal --disable-twolame --disable-fdkaac \
    --disable-shine --disable-speex --disable-gme --disable-sid --disable-ncurses --disable-lirc \
    --disable-xvideo --disable-gst-decode --disable-a52 --disable-libmpeg2 --disable-mad --disable-dca \
    --disable-libplacebo --disable-gnutls --disable-mod --disable-mpc --disable-shout --disable-sparkle \
    --disable-wasapi --disable-dsound --disable-schroedinger --disable-postproc --disable-soxr --disable-spatialaudio"
patch_sum=$(shasum -a 256 "$dir/bramble.patch" | cut -c1-64)
if [ "$(cat "$work/configured" 2>/dev/null || true)" != "$deps $options $patch_sum" ]; then
    rm -rf "$src"
fi
echo "$deps $options $patch_sum" > "$work/configured"
if [ ! -f "$src/configure" ]; then
    bramble_fetch "$work" "vlc-$version.tar.xz" "$sha256" \
        "https://download.videolan.org/pub/videolan/vlc/$version/vlc-$version.tar.xz"
    (cd "$src" && patch -p1 < "$dir/bramble.patch" >/dev/null) || { echo "!! bramble.patch does not apply to vlc $version" >&2; exit 1; }
fi
if [ ! -d "$work/wayland-$wayland_version" ]; then
    bramble_fetch "$work" "wayland-$wayland_version.tar.xz" "$wayland_sha256" \
        "https://gitlab.freedesktop.org/-/project/121/uploads/5f5d2e19a230e8b8250d9a7c2f280846/wayland-$wayland_version.tar.xz"
fi
(version=$wayland_version; bramble_wayland_scanner)
PATH=$work/wayland-host/bin:$PATH
export PATH
cd "$work"
eval "$(bramble_tool)"
mkdir -p "$work/cxx"
inc="-nostdinc++ -isystem $gcc_usr/include/c++/16.2.0 -isystem $gcc_usr/include/c++/16.2.0/$PORT_HOST -isystem $gcc_usr/include/c++/16.2.0/backward -isystem $gcc_usr/include"
cat > "$work/cxx/g++" <<WRAP
#!/bin/sh
link=-pie
for a in "\$@"; do case "\$a" in -c|-S|-E|-M|-MM) link= ;; esac; done
if [ -z "\$link" ]; then
    exec zig c++ -target $PORT_HOST -fPIE $inc "\$@"
fi
exec zig c++ -target $PORT_HOST -fPIE -pie -nostdlib++ $inc "\$@" $gcc_usr/lib64/libstdc++.a $gcc_usr/lib/gcc/$PORT_HOST/16.2.0/libgcc.a
WRAP
chmod 755 "$work/cxx/g++"
CXX=$work/cxx/g++
PKG_CONFIG_LIBDIR=$deps/usr/lib/pkgconfig:$work/wayland-host/lib/pkgconfig
PKG_CONFIG_SYSROOT_DIR=$deps
PKG_CONFIG_PATH=
CPPFLAGS="-I$deps/usr/include"
LDFLAGS="-L$deps/usr/lib"
CFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0 -Wno-date-time"
CXXFLAGS="-O2 -g0 -Wno-date-time"
export CXX PKG_CONFIG_LIBDIR PKG_CONFIG_SYSROOT_DIR PKG_CONFIG_PATH CPPFLAGS LDFLAGS CFLAGS CXXFLAGS
VLC_COMPILE_BY=bramble
VLC_COMPILE_HOST=bramble-sdk
export VLC_COMPILE_BY VLC_COMPILE_HOST
cd "$src"
if [ ! -f config.status ]; then
    ./configure --host=$PORT_HOST --build="$(sh autotools/config.guess)" --prefix=/usr $options \
        >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
fi
sed -e 's|^#define VLC_COMPILE_BY .*|#define VLC_COMPILE_BY "bramble"|' -e 's|^#define VLC_COMPILE_HOST .*|#define VLC_COMPILE_HOST "bramble-sdk"|' \
    -e 's|^#define CONFIGURE_LINE .*|#define CONFIGURE_LINE "./configure --host=$PORT_HOST --disable-shared (Bramble SDK port)"|' \
    -e "s|^#define VLC_COMPILER .*|#define VLC_COMPILER \"zig cc $(zig version) $PORT_HOST\"|" config.h > config.h.new
if cmp -s config.h config.h.new; then rm -f config.h.new; else mv config.h.new config.h; fi
make -j4 WAYLAND_SCANNER="$work/wayland-host/bin/wayland-scanner" >make.log 2>&1 || { grep -n "error" make.log | head -30; tail -20 make.log; exit 1; }
llvm=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin
rm -rf "$work/link"
mkdir -p "$work/link/plugins"
for a in modules/.libs/lib*_plugin.a; do
    name=${a##*/lib}
    name=${name%_plugin.a}
    "$llvm/rust-lld" -flavor gnu -r --whole-archive "$a" -o "$work/link/plugins/$name.o"
    "$llvm/llvm-objcopy" --wildcard --keep-global-symbol='vlc_entry*' "$work/link/plugins/$name.o"
done
for o in "$work"/link/plugins/*.o; do
    name=${o##*/}
    name=${name%.o}
    old=$("$llvm/llvm-nm" -g --defined-only "$o" | awk '$2 == "T" && $3 ~ /^vlc_entry__/ { sub(/^vlc_entry__/, "", $3); print $3 }')
    [ -n "$old" ] || { echo "!! vlc: $name has no entry point" >&2; exit 1; }
    [ "$old" = "$name" ] && continue
    "$llvm/llvm-objcopy" \
        --redefine-sym "vlc_entry__$old=vlc_entry__$name" \
        --redefine-sym "vlc_entry_copyright__$old=vlc_entry_copyright__$name" \
        --redefine-sym "vlc_entry_license__$old=vlc_entry_license__$name" \
        "$o"
done
for o in "$work"/link/plugins/*.o; do
    "$llvm/llvm-nm" -g --defined-only "$o" | awk '$2 == "T" && $3 ~ /^vlc_entry__/ { print $3 }'
done | sort > "$work/link/entries"
[ "$(wc -l < "$work/link/entries")" = "$(ls "$work"/link/plugins/*.o | wc -l)" ] || { echo "!! vlc: a plugin has no entry point or two share one" >&2; exit 1; }
[ -z "$(uniq -d "$work/link/entries")" ] || { echo "!! vlc: plugins share entry points: $(uniq -d "$work/link/entries")" >&2; exit 1; }
{
    echo 'typedef int (*vlc_plugin_cb)(void *, void *);'
    sed 's/.*/int &(void *, void *);/' "$work/link/entries"
    echo 'vlc_plugin_cb vlc_static_modules[] = {'
    sed 's/.*/    &,/' "$work/link/entries"
    echo '    0'
    echo '};'
} > "$work/link/modules.c"
"$CC" $CFLAGS -c "$work/link/modules.c" -o "$work/link/modules.o"
"$CC" $CFLAGS -I"$src/include" -c "$dir/main.c" -o "$work/link/main.o"
"$CXX" -static-pie -o "$work/link/vlc" "$work/link/main.o" "$work/link/modules.o" -L"$deps/usr/lib" \
    "$work"/link/plugins/*.o -Wl,--start-group lib/.libs/libvlc.a src/.libs/libvlccore.a compat/.libs/libcompat.a \
    -lavformat -lavcodec -lswresample -lswscale -lavutil -lass -lharfbuzz -lfribidi -lfontconfig -lfreetype \
    -lexpat -lxml2 -lpng16 -ljpeg -ldav1d -lopus -lvorbisenc -lvorbis -logg -lFLAC -lmpg123 -lmatroska -lebml \
    -ltag -ldvbpsi -lsamplerate -lwayland-client -lxkbcommon -lffi -lz -lm -Wl,--end-group >"$work/link/link.log" 2>&1 \
    || { grep -v "^ld.lld: warning" "$work/link/link.log" | head -40; exit 1; }
lib_name=vlc-bin
lib_version=$version
lib_depends=
lib_stamp=$(cat "$dir/build.sh" "$dir/main.c" "$dir/bramble.patch" "$dir/../lib.sh" | shasum -a 256 | cut -c1-64)
stage=$work/stage/vlc-bin
rm -rf "$stage" "$work/stage/vlc"
mkdir -p "$stage/usr/bin" "$stage/usr/share/licenses/$lib_name"
cp "$work/link/vlc" "$stage/usr/bin/vlc"
for l in ffmpeg libass harfbuzz fribidi fontconfig freetype expat libxml2 libpng libjpeg-turbo dav1d opus libvorbis libogg flac \
    mpg123 libmatroska libebml taglib libdvbpsi libsamplerate wayland wayland-protocols libxkbcommon libffi zlib; do
    [ -d "$deps/usr/share/licenses/$l" ] || { echo "!! vlc: no licence for $l in $deps" >&2; exit 1; }
    cp -R "$deps/usr/share/licenses/$l" "$stage/usr/share/licenses/$lib_name/"
done
bramble_tool_finish "$src/COPYING" "$src/COPYING.LIB" "$src/AUTHORS"
rm -f "$out/vlc.pkg"
cargo=$("$tool" env | sed -n 's/^# cargo: //p')
[ -n "$cargo" ] || { echo "!! vlc: bramble-app env gave no cargo command" >&2; exit 1; }
# Panic messages carry the paths of the toolchain and of this folder: they are cut to what says something to anybody.
cargo="$cargo --config 'target.$PORT_RUST_TRIPLE.rustflags=[\"--remap-path-prefix=$HOME/.rustup/toolchains=toolchain\",\"--remap-path-prefix=$HOME/.cargo=cargo\",\"--remap-path-prefix=$(cd "$dir/../../.." && pwd)=bramble\"]'"
(cd "$dir/launcher" && export CARGO_TARGET_DIR="$work/launcher" && eval "$cargo" >"$work/launcher.log" 2>&1) \
    || { tail -30 "$work/launcher.log"; exit 1; }
"$pack" "$work/launcher/$PORT_RUST_TRIPLE/release/vlc" "$out/vlc.app" --name vlc --version "$version" --title VLC \
    --permissions home,drives,network,window --opens "$(sed -n 's/^opens = \[\(.*\)\]$/\1/p' "$dir/../../apps/player/Bramble.toml" | tr -d '" ')" \
    --instances one --icon "$src/share/icons/256x256/vlc.png" --stack 1M >/dev/null
echo "$version" > "$out/vlc.version"
for p in vlc-bin.pkg vlc.app; do
    echo "built $out/$p ($(( $(wc -c < "$out/$p") >> 10 )) KiB)"
done
