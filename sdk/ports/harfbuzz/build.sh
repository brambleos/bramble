#!/bin/sh
set -eu
version=15.2.0
sha256=e2ec49090744383cdbe7df808c1cedaafba06a97be8dc4211fe546ba585f12cb
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp harfbuzz
rm -rf "$work/harfbuzz-$version"
bramble_fetch "$work" "harfbuzz-$version.tar.xz" "$sha256" \
    "https://github.com/harfbuzz/harfbuzz/releases/download/$version/harfbuzz-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start harfbuzz "$version" freetype
cd "$work/harfbuzz-$version"
bramble_lib_cmake -DHB_HAVE_FREETYPE=ON -DHB_HAVE_GLIB=OFF -DHB_HAVE_GOBJECT=OFF -DHB_HAVE_ICU=OFF \
    -DHB_HAVE_GRAPHITE2=OFF -DHB_BUILD_SUBSET=OFF -DHB_BUILD_UTILS=OFF -DHB_BUILD_TESTS=OFF \
    -DHB_BUILD_RASTER=OFF -DHB_BUILD_VECTOR=OFF -DHB_BUILD_GPU=OFF -DHB_BUILD_GPU_DEMO=OFF
nm=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-nm | head -1)
"$nm" --defined-only "$stage/usr/lib/libharfbuzz.a" 2>/dev/null | awk 'NF == 3 {print $3}' | sort -u > "$work/harfbuzz.defined"
"$nm" -u "$stage/usr/lib/libharfbuzz.a" 2>/dev/null | awk 'NF >= 1 && $NF !~ /:$/ {print $NF}' | sort -u > "$work/harfbuzz.undefined"
cxx=$(comm -23 "$work/harfbuzz.undefined" "$work/harfbuzz.defined" | grep -E '^_Z|__cxa|__gxx' || true)
[ -z "$cxx" ] || { echo "!! libharfbuzz.a needs a C++ runtime: $cxx" >&2; exit 1; }
bramble_lib_finish COPYING
