# PORT_ARCH decides the tuning and the loader path inside the container; lib.sh names it, and reading
# it again is harmless because every value in it is derived from PORT_ARCH alone. A browser port's
# own $dir is set before this file is read, so lib.sh is found from there.
. "$dir/../lib.sh"
browser_image=alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
browser_volume=${BRAMBLE_BROWSER_VOLUME:-bramble-browser}

bramble_browser_get() {
    _name=$1 _sum=$2
    shift 2
    [ ${#_sum} = 64 ] || { echo "!! $_name is pinned to a digest that is not 64 hex digits: '$_sum'" >&2; exit 1; }
    _cache=$work/dist/$_sum
    mkdir -p "$_cache"
    if [ ! -f "$_cache/$_name" ] || [ "$(bramble_sha256 "$_cache/$_name")" != "$_sum" ]; then
        rm -f "$_cache/$_name"
        for _u in "$@"; do
            echo "==> fetching $_name from $_u" >&2
            if curl -fsSL --retry 3 --max-time 1800 -o "$_cache/$_name.part" "$_u" \
                && [ "$(bramble_sha256 "$_cache/$_name.part")" = "$_sum" ]; then
                mv "$_cache/$_name.part" "$_cache/$_name"
                break
            fi
            rm -f "$_cache/$_name.part"
            echo "==> $_u did not deliver $_name with the pinned digest" >&2
        done
    fi
    [ -f "$_cache/$_name" ] || { echo "!! no mirror gave $_name with sha256 $_sum" >&2; exit 1; }
    browser_sources="${browser_sources:+$browser_sources }$_sum/$_name"
}

bramble_browser_stamp() {
    browser_name=$1
    shift
    browser_stamp=$(cat "$0" "$dir/../browser.sh" "$dir/../browser-inside.sh" "$@" | shasum -a 256 | cut -c1-64)
    browser_stamp=$browser_stamp-$PORT_ARCH
    if [ -z "${BRAMBLE_BROWSER_FORCE:-}" ] && [ -f "$work/$browser_name.browser-built" ] \
        && [ "$(cat "$work/$browser_name.browser-built")" = "$browser_stamp" ] && [ -e "$work/stage/$browser_name/${browser_out:-usr}" ]; then
        exit 0
    fi
    rm -f "$work/$browser_name.browser-built"
}

bramble_browser_run() {
    command -v docker >/dev/null 2>&1 || { echo "!! the browser ports build in Docker; start it first" >&2; exit 1; }
    gcc_usr=${BRAMBLE_GCC:-$dir/../../../build/gcc/out/usr}
    [ -f "$gcc_usr/lib/libc.so" ] || { echo "!! the browser ports need Bramble's musl; run make devtools first ($gcc_usr)" >&2; exit 1; }
    gcc_out=$(CDPATH= cd -- "$gcc_usr/.." && pwd -P)
    mkdir -p "$work/stage" "$work/logs"
    _start=$(date +%s)
    { cat "$dir/../browser-inside.sh"; cat; } > "$work/logs/$browser_name.sh"
    docker run --rm -i -e N="$browser_name" -e V="${version:-}" -e SOURCES="${browser_sources:-}" -e PORT_ARCH="$PORT_ARCH" -e J="${BRAMBLE_JOBS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu)}" \
        -v "$browser_volume:/v" -v "$work/dist:/dist:ro" -v "$work/stage:/stage" -v "$work/logs:/logs" \
        -v "$gcc_out:/bramble:ro" -v "$dir/..:/ports:ro" ${browser_mount:+-v "$browser_mount:/in:ro"} "$browser_image" sh -s < "$work/logs/$browser_name.sh" \
        || { echo "!! $browser_name failed; see $work/logs/$browser_name.log" >&2; tail -40 "$work/logs/$browser_name.log" >&2; exit 1; }
    echo "$(( $(date +%s) - _start ))" > "$work/logs/$browser_name.seconds"
    [ -e "$work/stage/$browser_name/${browser_out:-usr}" ] || { echo "!! $browser_name staged nothing" >&2; exit 1; }
    echo "$browser_stamp" > "$work/$browser_name.browser-built"
    echo "$browser_name ${version:-}: built in $(cat "$work/logs/$browser_name.seconds") s"
}

bramble_browser_pin() {
    version=$(sed -n 's/^version=//p' "$dir/build.sh" | head -n 1)
    sha256=$(sed -n 's/^sha256=//p' "$dir/build.sh" | head -n 1)
    [ -n "$version" ] && [ -n "$sha256" ] || { echo "!! no version or digest in $dir/build.sh" >&2; exit 1; }
}
