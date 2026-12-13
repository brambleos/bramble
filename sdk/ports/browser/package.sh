#!/bin/sh
set -eu
version=0.18.5.2
cog=0.18.5
webkit=2.54.4
icu=79.1
certs=2026-12-03
certs_sha256=e356a5219f234da64b8589947e3a6f1ed9fc0906358c8d354d804bf3c0ff2f12
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
pack=$3
out=$(bramble_abs "$4")
for p in wpewebkit cog icu mesa; do
    [ -d "$work/stage/$p/usr" ] || { echo "!! $p is not built; run make browser first" >&2; exit 1; }
done
browser_out=webkit-libs
(
set -- "$dir/mime.globs2" "$dir/icon.py"
for f in "$work"/*.browser-built; do
    [ "$f" = "$work/browser-pkg.browser-built" ] || set -- "$@" "$f"
done
bramble_browser_stamp browser-pkg "$@"
bramble_browser_get "cacert-$certs.pem" "$certs_sha256" "https://curl.se/ca/cacert-$certs.pem"
bramble_browser_run <<'IN'
bi_apk
P=/v/stage/browser-pkg
rm -rf "$P"
LIBS="libstdcxx zlib libffi pcre2 expat glib libpng libjpeg-turbo libwebp freetype fontconfig harfbuzz libxml2 sqlite openssl
wayland libxkbcommon libpsl nghttp2 brotli libsoup glib-networking libgpg-error libgcrypt libtasn1 libwpe libepoxy mesa"
runtime() {
    from=/v/stage/$1/usr
    to=$P/$2/usr
    mkdir -p "$to/lib" "$to/share/licenses/$2"
    for f in "$from"/lib/*.so*; do
        [ -e "$f" ] || continue
        so=$(readelf -d "$f" 2>/dev/null | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
        [ -n "$so" ] || continue
        [ -f "$to/lib/$so" ] || cp -L "$f" "$to/lib/$so"
    done
    [ ! -d "$from/share/licenses/$1" ] || cp -R "$from/share/licenses/$1" "$to/share/licenses/$2/"
}
for p in $LIBS; do
    runtime "$p" webkit-libs
done
L1=$P/webkit-libs/usr
mkdir -p "$L1/lib/gio/modules" "$L1/share/X11" "$L1/lib/ssl" "$L1/share/mime"
cp /v/stage/glib-networking/usr/lib/gio/modules/*.so "$L1/lib/gio/modules/"
cp -R /v/stage/libxkbcommon/usr/share/X11/xkb "$L1/share/X11/"
cp -RL /v/stage/fontconfig/usr/share/webkit-libs "$L1/share/"
cp /ports/browser/mime.globs2 "$L1/share/mime/globs2"
for s in $SOURCES; do
    case $s in
        */cacert-*.pem) cert=/dist/$s ;;
    esac
done
cp "$cert" "$L1/lib/ssl/cert.pem"
printf 'cert.pem: Mozilla CA certificates extracted by the curl project (%s), MPL-2.0\n' "${cert##*/}" > "$L1/share/licenses/webkit-libs/cacert"
runtime icu icu
runtime wpewebkit wpewebkit
W=$P/wpewebkit/usr
mkdir -p "$W/lib/wpe-webkit-2.0" "$W/libexec/wpe-webkit-2.0"
cp -R /v/stage/wpewebkit/usr/lib/wpe-webkit-2.0/injected-bundle "$W/lib/wpe-webkit-2.0/"
cp /v/stage/wpewebkit/usr/libexec/wpe-webkit-2.0/WPEWebProcess "$W/libexec/wpe-webkit-2.0/"
mkdir -p "$P/apps"
cp /v/stage/wpewebkit/usr/libexec/wpe-webkit-2.0/WPENetworkProcess "$P/apps/"
C=$P/cog-libs/usr
mkdir -p "$C/lib/cog" "$C/share/licenses/cog-libs"
cp -L /v/stage/cog/usr/lib/libcogcore.so.9 "$C/lib/cog/"
cp -R /v/stage/cog/usr/share/licenses/cog "$C/share/licenses/cog-libs/"
cp /v/stage/cog/usr/bin/cog "$P/apps/cog"
find "$P" -type f \( -name '*.so' -o -name '*.so.[0-9]*' -o -path '*/libexec/*' -o -path "$P/apps/*" \) -exec strip --strip-unneeded {} + 2>> "$L"
find "$P" -type d -exec chmod 755 {} +
find "$P" -type f -exec chmod 644 {} +
find "$P" -type f \( -name '*.so' -o -name '*.so.[0-9]*' -o -path '*/libexec/*' -o -path "$P/apps/*" \) -exec chmod 755 {} +
for p in webkit-libs icu wpewebkit cog-libs; do
    du -sk "$P/$p" >> "$L"
done
rm -rf /stage/browser-pkg
cp -a "$P" /stage/browser-pkg
IN
)
s=$work/stage/browser-pkg
mkdir -p "$out" "$s/browser/usr/share/doc/browser"
python3 -I "$dir/icon.py" "$work/browser.png"
"$pack" "$s/apps/WPENetworkProcess" "$s/wpewebkit/usr/libexec/wpe-webkit-2.0/WPENetworkProcess" --name wpe-network-process \
    --version "$webkit" --title "WPE WebKit network process" --permissions network,home --launchpad no >/dev/null
chmod 755 "$s/wpewebkit/usr/libexec/wpe-webkit-2.0/WPENetworkProcess"
printf 'Browser: Cog %s on WPE WebKit %s. Open it from Launchpad; Cmd+L types an address.\n' "$cog" "$webkit" \
    > "$s/browser/usr/share/doc/browser/README"
"$pack" --kind files "$s/webkit-libs" "$out/webkit-libs.pkg" --name webkit-libs --version "$webkit" >/dev/null
"$pack" --kind files "$s/icu" "$out/icu.pkg" --name icu --version "$icu" >/dev/null
"$pack" --kind files "$s/wpewebkit" "$out/wpewebkit.pkg" --name wpewebkit --version "$webkit" --depends webkit-libs,icu >/dev/null
"$pack" --kind files "$s/cog-libs" "$out/cog-libs.pkg" --name cog-libs --version "$version" >/dev/null
"$pack" "$s/apps/cog" "$out/cog.app" --name cog --version "$version" --title Browser --permissions network,home \
    --launchpad yes --icon "$work/browser.png" >/dev/null
"$pack" --kind files "$s/browser" "$out/browser.pkg" --name browser --version "$version" \
    --depends cog,cog-libs,wpewebkit,webkit-libs,icu,web-fonts >/dev/null
echo "$webkit" > "$out/webkit-libs.version"
echo "$icu" > "$out/icu.version"
echo "$webkit" > "$out/wpewebkit.version"
echo "$version" > "$out/cog-libs.version"
echo "$version" > "$out/cog.version"
echo "$version" > "$out/browser.version"
for p in webkit-libs.pkg icu.pkg wpewebkit.pkg cog-libs.pkg cog.app browser.pkg; do
    echo "built $out/$p ($(( $(wc -c < "$out/$p") >> 10 )) KiB)"
done
