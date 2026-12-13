#!/bin/sh
set -eu

version=8.24.0
sha256=fc2186817a3966cc99567da5d7284bcd5ed0538d654a634f666ebeeeebe4b174
certs=2026-12-03
certs_sha256=e356a5219f234da64b8589947e3a6f1ed9fc0906358c8d354d804bf3c0ff2f12

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
ssl=$(bramble_abs "$5")
src=$work/curl-$version
stage=$work/stage/curl
bramble_stamp "$work" curl "$0" "$out/curl.pkg"
[ -f "$ssl/lib/libssl.a" ] && [ -f "$ssl/lib/libz.a" ] || { echo "!! no static OpenSSL and zlib in $ssl; run make libs" >&2; exit 1; }

rm -rf "$src"
bramble_fetch "$work" "curl-$version.tar.xz" "$sha256" "https://curl.se/download/curl-$version.tar.xz"
cache=$work/dist/$certs_sha256
mkdir -p "$cache"
if [ ! -f "$cache/cacert.pem" ] || [ "$(bramble_sha256 "$cache/cacert.pem")" != "$certs_sha256" ]; then
    curl -fsSL --retry 3 -o "$cache/cacert.pem.part" "https://curl.se/ca/cacert-$certs.pem"
    [ "$(bramble_sha256 "$cache/cacert.pem.part")" = "$certs_sha256" ] || { echo "!! cacert-$certs.pem does not match its pinned digest" >&2; exit 1; }
    mv "$cache/cacert.pem.part" "$cache/cacert.pem"
fi
cd "$work"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --disable-shared --enable-static --with-openssl="$ssl" \
    --with-zlib="$ssl" --without-libpsl --without-brotli --without-zstd --without-libidn2 --without-nghttp2 \
    --without-libssh2 --disable-ldap --disable-ldaps --with-ca-bundle=/usr/share/curl/cacert.pem \
    --without-ca-path LDFLAGS=-static LIBS=-lpthread >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
[ -f docs/cmdline-opts/curl.1 ] || { echo "!! curl.1 was not generated" >&2; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/src/curl" "$stage" curl "$version" home,drives,network
mkdir -p "$stage/usr/share/curl" "$stage/usr/share/licenses/curl"
cp "$src/docs/cmdline-opts/curl.1" "$stage/usr/share/curl/curl.1"
cp "$cache/cacert.pem" "$stage/usr/share/curl/cacert.pem"
cp "$dir/LICENSE" "$stage/usr/share/licenses/curl/"
printf 'cacert.pem: Mozilla CA certificates extracted by the curl project on %s, MPL-2.0\n' "$certs" \
    > "$stage/usr/share/licenses/curl/CERTIFICATES"
bramble_net_package "$stage" "$out" curl "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
