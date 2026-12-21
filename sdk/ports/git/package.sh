#!/bin/sh
set -eu

version=2.56.1
# The package counts its own changes in a fourth number: 2.56.1.1 is the first with the helpers for x86_64.
pkgversion=2.56.1.1

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
stage=$work/stage/git
apps=$work/apps

sh "$dir/build.sh" "$work" "$tool" "$pack" "$apps"
src=$work/git-$version
cd "$work"
eval "$(bramble_tool)"
"$CC" -Os -static -Wl,--strip-all "$dir/dashed.c" -o "$work/git-dashed"
file "$work/git-dashed" | grep -q "$PORT_FILE_ARCH" || { echo "!! git-dashed is not an $PORT_ARCH binary" >&2; exit 1; }

rm -rf "$stage"
mkdir -p "$stage/usr/bin" "$stage/usr/libexec/git-core" "$stage/usr/share/git-core" "$stage/usr/share/man" "$stage/usr/share/licenses/git"
cp "$apps/git.app" "$stage/usr/bin/git"
chmod 755 "$stage/usr/bin/git"
for name in git git-upload-pack git-receive-pack git-upload-archive; do
    cp "$work/git-dashed" "$stage/usr/libexec/git-core/$name"
    chmod 755 "$stage/usr/libexec/git-core/$name"
done
cp -R "$work/usr/share/git-core/templates" "$stage/usr/share/git-core/"
for d in man1 man5 man7; do
    mkdir -p "$stage/usr/share/man/$d"
    cp "$work/usr/share/man/$d"/*.gz "$stage/usr/share/man/$d/"
done
cp "$src/COPYING" "$stage/usr/share/licenses/git/"
cp "$dir/../zlib/LICENSE" "$stage/usr/share/licenses/git/LICENSE.zlib"
find "$stage" -type d -exec chmod 755 {} +
find "$stage/usr/share" -type f -exec chmod 644 {} +
"$pack" --kind files "$stage" "$out/git.pkg" --name git --version "$pkgversion" >/dev/null
echo "$pkgversion" > "$out/git.version"
echo "built $out/git.pkg ($pkgversion)"
