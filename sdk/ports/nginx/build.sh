#!/bin/sh
set -eu

version=1.30.9
sha256=ac9d2bdee6da1f98e12eedf25775048dab2ca2253a4979f54f0402eaaf414039

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../net.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
libs=$(bramble_abs "$5")
src=$work/nginx-$version
stage=$work/stage/nginx
for f in libssl.a libcrypto.a libz.a libpcre2-8.a; do
    [ -f "$libs/lib/$f" ] || { echo "!! no $f in $libs/lib; run make libs" >&2; exit 1; }
done
inputs=$work/nginx.inputs
cat "$dir/build.sh" "$dir/bramble.patch" "$dir/cross-answers" "$dir/nginx.conf" "$dir/index.html" "$dir/tmpfiles.conf" > "$inputs"
for f in libssl.a libcrypto.a libz.a libpcre2-8.a; do
    bramble_sha256 "$libs/lib/$f" >> "$inputs"
done
bramble_stamp "$work" nginx "$inputs" "$out/nginx.pkg"

rm -rf "$src"
bramble_fetch "$work" "nginx-$version.tar.gz" "$sha256" "https://nginx.org/download/nginx-$version.tar.gz"
cd "$src"
patch -p1 -s < "$dir/bramble.patch"
ln -s "$libs" bramble-libs
cd "$work"
eval "$(bramble_tool)"
cd "$src"
NGX_CROSS_ANSWERS="$dir/cross-answers" ./configure --crossbuild=Linux::$PORT_CPU --with-cc=cc \
    --with-cc-opt="-O2 -Ibramble-libs/include -Wno-error" --with-ld-opt="-Lbramble-libs/lib -static" \
    --prefix=/usr/share/nginx --sbin-path=/usr/bin/nginx --modules-path=/usr/lib/nginx/modules \
    --conf-path=/etc/nginx/nginx.conf --error-log-path=/var/log/nginx/error.log \
    --http-log-path=/var/log/nginx/access.log --pid-path=/run/nginx.pid --lock-path=/run/nginx.lock \
    --http-client-body-temp-path=/var/lib/nginx/body --http-proxy-temp-path=/var/lib/nginx/proxy \
    --http-fastcgi-temp-path=/var/lib/nginx/fastcgi --http-uwsgi-temp-path=/var/lib/nginx/uwsgi \
    --http-scgi-temp-path=/var/lib/nginx/scgi --user=_www --group=_www \
    --with-poll_module --with-http_ssl_module --with-http_v2_module --with-http_realip_module \
    --with-http_stub_status_module --with-http_gzip_static_module --with-http_auth_request_module \
    --with-stream --with-stream_ssl_module --with-stream_realip_module --with-stream_ssl_preread_module \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
[ -f objs/nginx.8 ] || { echo "!! nginx.8 was not generated" >&2; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/objs/nginx" "$stage" nginx "$version" home,drives,network,accounts,shell
mkdir -p "$stage/usr/etc/nginx" "$stage/usr/share/nginx/html" "$stage/usr/lib/tmpfiles.d" "$stage/usr/share/licenses/nginx"
cp "$dir/nginx.conf" "$stage/usr/etc/nginx/nginx.conf"
for f in mime.types fastcgi_params fastcgi.conf scgi_params uwsgi_params koi-utf koi-win win-utf; do
    cp "$src/conf/$f" "$stage/usr/etc/nginx/$f"
done
cp "$dir/index.html" "$stage/usr/share/nginx/html/index.html"
cp "$src/html/50x.html" "$stage/usr/share/nginx/html/50x.html"
cp "$dir/tmpfiles.conf" "$stage/usr/lib/tmpfiles.d/nginx.conf"
bramble_man "$stage" "$src/objs/nginx.8"
cp "$src/LICENSE" "$stage/usr/share/licenses/nginx/LICENSE"
cp "$libs/share/licenses/pcre2/LICENCE.md" "$stage/usr/share/licenses/nginx/pcre2-LICENCE.md"
cp "$libs/share/licenses/openssl/LICENSE.txt" "$stage/usr/share/licenses/nginx/openssl-LICENSE.txt"
cp "$libs/share/licenses/zlib/LICENSE" "$stage/usr/share/licenses/nginx/zlib-LICENSE"
printf 'nginx %s: BSD-2-Clause, LICENSE\nlinked in: PCRE2 %s, BSD-3-Clause WITH PCRE2-exception, pcre2-LICENCE.md; OpenSSL %s, Apache-2.0, openssl-LICENSE.txt; zlib %s, Zlib, zlib-LICENSE\n' \
    "$version" "$(cat "$libs/../../pkg/pcre2.version")" "$(cat "$libs/../../pkg/openssl.version")" "$(cat "$libs/../../pkg/zlib.version")" \
    > "$stage/usr/share/licenses/nginx/COMPONENTS"
bramble_net_package "$stage" "$out" nginx "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
