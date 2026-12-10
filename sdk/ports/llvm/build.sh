#!/bin/sh
set -eu
version=22.1.8
sha256=922f1817a0df7b1489272d18134ee0087a8b068828f87ac63b9861b1a9965888
image=alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
work=$(bramble_abs "$1")
gcc_usr=${BRAMBLE_GCC:-$dir/../../../build/gcc/out/usr}
[ -x "$gcc_usr/bin/g++" ] || { echo "!! LLVM is built with Bramble's own gcc; run make devtools first ($gcc_usr)" >&2; exit 1; }
gcc_out=$(CDPATH= cd -- "$gcc_usr/.." && pwd -P)
out=$work/llvm
stamp=$(cat "$0" "$dir/inside.sh" "$dir/llvm-config" "$dir/static.patch" | shasum -a 256 | cut -c1-64)
if [ -f "$work/llvm.built" ] && [ "$(cat "$work/llvm.built")" = "$stamp" ] && [ -x "$out/usr/bin/llvm-config" ]; then
    exit 0
fi
rm -f "$work/llvm.built"
name=llvm-project-$version.src.tar.xz
cache=$work/dist/$sha256
mkdir -p "$cache"
if [ ! -f "$cache/$name" ] || [ "$(bramble_sha256 "$cache/$name")" != "$sha256" ]; then
    echo "==> fetching $name" >&2
    curl -fsSL --retry 3 --max-time 1800 -o "$cache/$name.part" \
        "https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/$name"
    [ "$(bramble_sha256 "$cache/$name.part")" = "$sha256" ] || { rm -f "$cache/$name.part"; echo "!! $name does not match its pinned SHA-256" >&2; exit 1; }
    mv "$cache/$name.part" "$cache/$name"
fi
rm -rf "$out"
mkdir -p "$out"
start=$(date +%s)
docker run --rm -e V="$version" -v bramble-llvm-src:/src -v "$cache:/dist:ro" -v "$gcc_out:/bramble:ro" -v "$out:/work" \
    -v "$dir:/port:ro" "$image" sh /port/inside.sh || { tail -30 "$out/build.log" 2>/dev/null; exit 1; }
echo "$(( $(date +%s) - start ))" > "$out/seconds.txt"
mkdir -p "$out/usr/bin"
cp "$dir/llvm-config" "$out/usr/bin/llvm-config"
chmod 755 "$out/usr/bin/llvm-config"
[ "$("$out/usr/bin/llvm-config" --version)" = "$version" ] || { echo "!! the cross llvm-config does not answer" >&2; exit 1; }
files=$("$out/usr/bin/llvm-config" --libfiles)
[ -n "$files" ] || { echo "!! the cross llvm-config names no libraries" >&2; exit 1; }
for l in $files; do
    [ -f "$l" ] || { echo "!! $l was not built" >&2; exit 1; }
done
echo "$stamp" > "$work/llvm.built"
echo "LLVM $version: $(cat "$out/size.txt") of libraries, built in $(cat "$out/seconds.txt") s"
