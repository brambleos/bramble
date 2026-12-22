#!/bin/sh
# The ArtCraft suite (https://github.com/storytold): build.sh WORK WRAPPER PACK OUT [APP...]
#
# Makes two packages for each program: NAME-app.app, the small program with the icon that the
# Launchpad starts, and NAME.pkg, the program itself as a library. README.md says why.
# ARTCRAFT_GIT names another place to fetch the sources from, a folder of clones for example.
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
sdk=$(CDPATH= cd -- "$dir/../.." && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")/artcraft
pack=$3
out=$(bramble_abs "$4")
shift 4
mkdir -p "$work"
[ $# -gt 0 ] || set -- wordcraft gridcraft deckcraft photocraft pdfcraft vectorcraft

# A commit is its own check sum, so nothing else is pinned: git refuses other contents.
app_pins() {
    i18n= opens= perms=home,drives,window
    case $1 in
        wordcraft)
            version=0.21.0 commit=a82db09797ea6cb916c4e85915061756f82324fe
            egui=dab3e05b3ee4636814834c5d846e12ebcf133dc6 i18n=02f5956811881daad9ea25c87501671b1e140a97
            title=WordCraft opens=docx,docm,dotx,doc,odt,rtf ;;
        gridcraft)
            version=0.20.0 commit=22f12917331d5c8c0672ff8eb594ec8b340f59c3
            egui=2bb73d8a200c75634e547460124e6ed1b280547f
            title=GridCraft opens=xlsx,xlsm,xls,xlsb,ods,csv,tsv ;;
        deckcraft)
            version=0.20.0 commit=3551bfe16af915d8dea1f86f8ebdd1f1e09be170
            egui=07c20531f89717e461c0f387dd1f9649553f9321 i18n=e388c15f1b3a5f0c4b6a8f7a9f1a2024f7aca832
            title=DeckCraft opens=pptx,pptm,ppsx,potx,ppt,odp ;;
        photocraft)
            version=0.24.6 commit=423fc85506febfdaa68105868bbf8e0e1220f3f3
            egui=600b52a40c0198f45567e3768eb359182aae7675 i18n=e56d26244bbac099bfd42e23fb12f78a4be418a7
            title=PhotoCraft opens=psd,psb,xcf,ora ;;
        pdfcraft)
            version=0.23.1 commit=1d741785942810d59c206ff789bfda8d5dc92ebb
            egui=c4550042e06a4bb43b2c453464b21e247e295dff i18n=866aff71dd63d8369eb100b9c432b5af1400c22a
            title=PdfCraft opens=pdf ;;
        vectorcraft)
            version=0.25.3 commit=9d89e9005477d1bd60e6e140079e50e626231ce9
            egui=600b52a40c0198f45567e3768eb359182aae7675
            title=VectorCraft opens=ai,svg,svgz,eps ;;
        *) echo "!! no ArtCraft program called $1" >&2; exit 1 ;;
    esac
}

git_get() { # git_get NAME COMMIT FOLDER: exactly that commit, without its history
    [ "$(git -C "$3" rev-parse HEAD 2>/dev/null)" = "$2" ] && return 0
    rm -rf "$3"
    git init -q "$3"
    git -C "$3" fetch -q --depth 1 "${ARTCRAFT_GIT:-https://github.com/storytold}/$1" "$2"
    git -C "$3" -c advice.detachedHead=false checkout -q FETCH_HEAD
    [ "$(git -C "$3" rev-parse HEAD)" = "$2" ]
}

# The compiler for the C parts, the libraries to link with, and where rustc keeps its start files.
# zig checks C for undefined behaviour where a build script sets no optimisation (aws-lc-sys, in
# PdfCraft); the functions such checks call are in no library here, so the wrapper turns them off.
tc=$work/tools-$PORT_ARCH
mkdir -p "$tc/lib"
for t in cc:cc cxx:c++; do
    cat > "$tc/${t%%:*}" <<EOF
#!/bin/sh
n=\$#
while [ \$n -gt 0 ]; do a=\$1; shift; n=\$((n - 1)); case "\$a" in --target=*) ;; *) set -- "\$@" "\$a" ;; esac; done
exec zig ${t##*:} -target $PORT_HOST $PORT_TUNE -fPIC "\$@" -fno-sanitize=undefined
EOF
done
printf '#!/bin/sh\nexec zig ar "$@"\n' > "$tc/ar"
chmod 755 "$tc/cc" "$tc/cxx" "$tc/ar"
export RUSTUP_TOOLCHAIN=${ARTCRAFT_RUST:-stable}
sysroot=$(rustc --print sysroot)
host=$(rustc -vV | sed -n 's/^host: //p')
export RUST_LLD=$sysroot/lib/rustlib/$host/bin/rust-lld
crt=$sysroot/lib/rustlib/$PORT_RUST_TRIPLE/lib/self-contained
[ -x "$RUST_LLD" ] && [ -f "$crt/Scrt1.o" ] || { echo "!! rustup target add $PORT_RUST_TRIPLE" >&2; exit 1; }
# musl keeps all of these in one file; the unwinder is the one Rust brings.
case $PORT_ARCH in aarch64) musl=gcc/out ;; *) musl=muslx86 ;; esac
libc=${ARTCRAFT_LIBC:-$sdk/../build/$musl/lib/ld-musl-$PORT_CPU.so.1}
[ -f "$libc" ] || { echo "!! no $libc: build the C library of $PORT_ARCH first" >&2; exit 1; }
ln -sf "$(CDPATH= cd -- "$(dirname -- "$libc")" && pwd -P)/$(basename "$libc")" "$tc/lib/libc.so"
for l in dl m pthread rt util; do printf '!<arch>\n' > "$tc/lib/lib$l.a"; done
cp -f "$crt/libunwind.a" "$tc/lib/libgcc_s.a"

# One Pi package serves the Pi 3, 4 and 5; armv8-a, the C name for that, is not a name rustc has.
case $PORT_ARCH in aarch64) cpu=${ARTCRAFT_CPU:-generic} ;; *) cpu=${ARTCRAFT_CPU:-$PORT_CPU_MODEL} ;; esac
up=$(printf %s "$PORT_RUST_TRIPLE" | tr 'a-z-' 'A-Z_')
low=$(printf %s "$PORT_RUST_TRIPLE" | tr - _)
export "CC_$low=$tc/cc" "CXX_$low=$tc/cxx" "AR_$low=$tc/ar"
export "CARGO_TARGET_${up}_RUSTFLAGS=-C target-feature=-crt-static -C relocation-model=pic -C target-cpu=$cpu -C linker=$dir/link/ld.lld -C linker-flavor=ld.lld -C link-self-contained=yes -L native=$tc/lib"
export CARGO_NET_GIT_FETCH_WITH_CLI=true

# opt-level 2 instead of s makes a package a third larger and a typed letter twice as fast. Link
# time optimisation makes code for a program, which cannot go into a library (README.md).
# PhotoCraft made that way has 200 MB of code and no longer fits a package, so there only what works
# on pixels is made for speed.
hot="bramble-egui epaint egui emath ecolor skrifa read-fonts vello_common vello_cpu tiny-skia tiny-skia-path miniz_oxide flate2 memchr image zune-jpeg png"
profile_of() {
    level=2 fast=$hot
    case $1 in
        photocraft)
            level='"s"'
            for c in algo color compose engine-paint format geom paint raster raw vector; do fast="$fast photocraft-$c"; done ;;
        vectorcraft)
            level='"s"'
            for c in brush color doc effects freehand render text; do fast="$fast vectorcraft-$c"; done ;;
    esac
    profile="--config profile.release.opt-level=$level --config profile.release.codegen-units=1 --config profile.release.lto=false"
    for c in $fast; do profile="$profile --config profile.release.package.$c.opt-level=3"; done
}

for app in "$@"; do
    app_pins "$app"
    profile_of "$app"
    src=$work/$app-$version
    eg=$work/egui-$(printf %.7s "$egui")
    git_get "$app" "$commit" "$src"
    git_get egui "$egui" "$eg"
    git -C "$src" checkout -q -f && git -C "$src" clean -q -f -d
    git -C "$eg" checkout -q -f && git -C "$eg" clean -q -f -d
    python3 -I "$dir/eframe/hook.py" "$eg" "$dir/eframe/bramble.rs" "$sdk"
    sed "s|@SDK@|$sdk|g" "$dir/patches/$app.patch" | git -C "$src" apply --whitespace=nowarn
    unset CRAFT_I18N_DIR
    if [ -n "$i18n" ]; then
        git_get craft-i18n "$i18n" "$work/i18n-$(printf %.7s "$i18n")"
        export CRAFT_I18N_DIR=$work/i18n-$(printf %.7s "$i18n")
    fi
    set -f
    patches=
    for c in ecolor emath epaint epaint_default_fonts egui egui-winit egui-wgpu egui_glow egui_extras egui_kittest egui_system_font_provider eframe egui_demo_lib egui_inspection; do
        patches="$patches --config patch.crates-io.$c.path=\"$eg/crates/$c\""
    done
    for c in rfd arboard; do patches="$patches --config patch.crates-io.$c.path=\"$dir/$c\""; done
    echo "==> $app $version" >&2
    # shellcheck disable=SC2086
    (cd "$src" && cargo rustc --release --locked --target "$PORT_RUST_TRIPLE" --target-dir "$work/target" \
        -p "$app" --bin "$app" $patches $profile -- -C strip=symbols)
    st=$work/stage-$app
    rm -rf "$st"
    mkdir -p "$st/usr/lib/artcraft/$app" "$st/usr/share/licenses/$app"
    # Says to the program that there are file dialogs, see dialogs_are_there in eframe/bramble.rs.
    printf '#!/bin/sh\n# The file dialogs of %s are its own. This only answers "cancelled".\nexit 1\n' "$title" > "$st/usr/lib/artcraft/$app/zenity"
    chmod 755 "$st/usr/lib/artcraft/$app/zenity"
    cp "$work/target/$PORT_RUST_TRIPLE/release/$app" "$st/usr/lib/artcraft/lib$app.so"
    (cd "$src" && python3 -I "$dir/notices.py" "$app" "$PORT_RUST_TRIPLE" $patches > "$st/usr/share/licenses/$app/crates.txt")
    set +f
    # VectorCraft's build leaves some of its typefaces in a folder that the program reads.
    if [ "$app" = vectorcraft ]; then
        mkdir -p "$st/usr/share/$app"
        cp -R "$(ls -td "$work/target/$PORT_RUST_TRIPLE"/release/build/vectorcraft-text*/out/font-folder "$work/target/$PORT_RUST_TRIPLE"/release/build/vectorcraft-text/*/out/font-folder 2>/dev/null | head -1)" "$st/usr/share/$app/fonts"
    fi
    if [ -d "$src/licenses" ]; then cp -R "$src/licenses" "$st/usr/share/licenses/$app/"; fi
    for f in LICENSE-APACHE LICENSE-MIT NOTICE ATTRIBUTION.md; do cp "$src/$f" "$st/usr/share/licenses/$app/"; done
    ARCH=$PORT_CPU "$dir/link/start.sh" "$st/usr/lib/artcraft/lib$app.so" "$crt" "$tc/lib" "$work/$app-start"
    "$pack" "$work/$app-start" "$out/$app-app.app" --name "$app-app" --version "$version" --title "$title" \
        --permissions "$perms" --stack 8M --arch "$PORT_ARCH" --opens "$opens" \
        --icon "$src/assets/app-icon/hicolor/256x256/apps/ai.storyteller.$app.png"
    "$pack" --kind files "$st" "$out/$app.pkg" --name "$app" --version "$version" --depends "$app-app" --arch "$PORT_ARCH"
    echo "$version" > "$out/$app.version"
    echo "$version" > "$out/$app-app.version"
done
