#!/bin/sh
set -eu
version=26.15.0
sha256=b41e7fba2d7ecb25d3a6155bb6a4308023ac1df783e05ae078d3e24340235f4b
image=alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
gcc_usr=${BRAMBLE_GCC:-$dir/../../../build/gcc/out/usr}
[ -x "$gcc_usr/bin/g++" ] || { echo "!! node is built with Bramble's own gcc; run make devtools first ($gcc_usr)" >&2; exit 1; }
gcc_out=$(CDPATH= cd -- "$gcc_usr/.." && pwd -P)
build=$work/node
stamp=$( (echo "$version $sha256 $image"; cat "$dir/inside.sh" "$dir/jitnote.S" "$dir"/include/*/*.h) | shasum -a 256 | cut -c1-64)
name=node-v$version.tar.xz
cache=$work/dist/$sha256
if [ "$(cat "$work/node.built" 2>/dev/null)" != "$stamp" ] || [ ! -x "$build/stage/usr/bin/node" ]; then
    rm -f "$work/node.built"
    mkdir -p "$cache" "$build"
    if [ ! -f "$cache/$name" ] || [ "$(bramble_sha256 "$cache/$name")" != "$sha256" ]; then
        echo "==> fetching $name" >&2
        curl -fsSL --retry 3 --max-time 1800 -o "$cache/$name.part" "https://nodejs.org/dist/v$version/$name"
        [ "$(bramble_sha256 "$cache/$name.part")" = "$sha256" ] || { rm -f "$cache/$name.part"; echo "!! $name does not match its pinned SHA-256" >&2; exit 1; }
        mv "$cache/$name.part" "$cache/$name"
    fi
    start=$(date +%s)
    docker run --rm -e V="$version" -e J="${NODE_JOBS:-8}" -v bramble-node-src:/src -v "$cache:/dist:ro" -v "$gcc_out:/bramble:ro" \
        -v "$build:/work" -v "$dir:/port:ro" "$image" sh /port/inside.sh || { tail -30 "$build/build.log" 2>/dev/null; exit 1; }
    echo "$(( $(date +%s) - start ))" > "$build/seconds.txt"
    echo "$stamp" > "$work/node.built"
fi
[ "$pack" != none ] || exit 0
. "$dir/../lib.sh"
lib_name=node
lib_version=$version
lib_depends=
lib_stamp=$stamp
stage=$work/stage/node
rm -rf "$stage"
mkdir -p "$work/stage"
cp -R "$build/stage" "$stage"
rm -rf "$stage/usr/bin/npm" "$stage/usr/bin/npx" "$stage/usr/bin/corepack" "$stage/usr/lib/node_modules/corepack" "$stage/usr/share/systemtap"
for t in npm npx; do
    printf '#!/usr/bin/node\nrequire("/usr/lib/node_modules/npm/bin/%s-cli.js")\n' "$t" > "$stage/usr/bin/$t"
    chmod 755 "$stage/usr/bin/$t"
done
strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip | head -1)
"$strip_tool" --strip-all -o "$stage/usr/bin/.node.tmp" "$stage/usr/bin/node"
"$pack" "$stage/usr/bin/.node.tmp" "$stage/usr/bin/node" --name node --version "$version" \
    --permissions home,drives,network,shell,jit --launchpad no --stack 8M > /dev/null
rm -f "$stage/usr/bin/.node.tmp"
chmod 755 "$stage/usr/bin/node"
links=$(find "$stage" -type l)
[ -z "$links" ] || { echo "!! links left in the package: $links" >&2; exit 1; }
bramble_tool_finish "$build/LICENSE"
