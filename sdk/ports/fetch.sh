# Fetch and verify one upstream tarball for a port, then unpack it into the work directory.
#
#   . "$dir/fetch.sh"
#   bramble_fetch "$work" unzip60.tar.gz \
#       036d96991646d0449ed0aa952e4fbe21b476ce994abc276e49d30e686708bd37 \
#       https://mirror-one/... https://mirror-two/...
#
# The pinned digest is the port's promise, so it is also the cache key: a tarball is stored under
# the directory named after its digest, which means a second mirror can supply the same file under a
# different name and every URL is tried until one matches. A mirror that starts serving something
# else fails here, loudly, instead of building a surprising binary later. GNU, GitHub and libarchive
# sign their releases with OpenPGP and publish no plain-text SHA-256, so the digests in the ports are
# the ones Bramble computed from the canonical release. Info-ZIP is the exception with a mirror list,
# because upstream has no script-fetchable download endpoint at all today - see sdk/ports/zip/README.md.

# Set BRAMBLE_DRY_RUN=1 to print each command a port would run instead of running it. It is what
# the aarch64 no-change check compares: the same port, run twice, with the expanded commands diffed.
# It is a debugging aid only and a build never sets it.
bramble_dry_run() {
    [ -n "${BRAMBLE_DRY_RUN:-}" ] || return 1
    printf '+ %s\n' "$*"
    return 0
}

bramble_sha256() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        sha256sum "$1" | cut -d' ' -f1
    fi
}

# Ports cd around while they build, so the directories they are handed are resolved to absolute
# paths once, however the caller spelled them.
bramble_abs() {
    mkdir -p "$1" && (CDPATH= cd -- "$1" && pwd -P)
}

# bramble_fetch <work> <file> <sha256> <url> [url ...]
# The tree is unpacked only when it is not there already, so a port that stopped mid-build can be
# resumed; the caller says which directory the tarball creates, because that is the directory a port
# then cd's into.
bramble_fetch() {
    _work=$1 _name=$2 _sum=$3
    shift 3
    if [ ${#_sum} != 64 ]; then
        echo "!! $_name is pinned to a digest that is not 64 hex digits: '$_sum'" >&2
        exit 1
    fi
    _cache="$_work/dist/$_sum"
    mkdir -p "$_cache"
    if [ ! -f "$_cache/$_name" ] || [ "$(bramble_sha256 "$_cache/$_name")" != "$_sum" ]; then
        rm -f "$_cache/$_name"
        for _u in "$@" "${BRAMBLE_SOURCES:-http://pkg.brambleos.org/pool/src}/$_name"; do
            echo "==> fetching $_name from $_u" >&2
            if curl -fsSL --retry 3 --max-time 900 -o "$_cache/$_name.part" "$_u" \
                && [ "$(bramble_sha256 "$_cache/$_name.part")" = "$_sum" ]; then
                mv "$_cache/$_name.part" "$_cache/$_name"
                break
            fi
            rm -f "$_cache/$_name.part"
            echo "==> $_u did not deliver $_name with the pinned digest" >&2
        done
    fi
    if [ ! -f "$_cache/$_name" ]; then
        echo "!! no mirror gave $_name with sha256 $_sum" >&2
        exit 1
    fi
    tar -xf "$_cache/$_name" -C "$_work"
}

# Only rebuild when this script changed, which is how `make archivers` stays cheap on a warm tree.
# Call it before anything is fetched; it exits 0 for you when the port is current.
bramble_stamp() { # bramble_stamp <work> <port-name> <script> [artifact ...]
    _stamp_file=$1/$2.built
    _new=$(shasum -a 256 "$3" | cut -c1-64)
    shift 3
    bramble_new_stamp=$_new
    bramble_stamp_file=$_stamp_file
    export bramble_new_stamp bramble_stamp_file
    if [ -f "$_stamp_file" ] && [ "$(cat "$_stamp_file")" = "$_new" ]; then
        for _a in "$@"; do
            # `make apps` clears the output directory, so a stamp that outruns its own results has to
            # let the port run again rather than claim the work is done.
            if [ ! -e "$_a" ]; then
                return 0
            fi
        done
        exit 0
    fi
}

bramble_current() {
    _cur_file=$1/$2.built
    _cur_sum=$(shasum -a 256 "$3" | cut -c1-64)
    shift 3
    [ -f "$_cur_file" ] && [ "$(cat "$_cur_file")" = "$_cur_sum" ] || return 1
    for _a in "$@"; do
        [ -e "$_a" ] || return 1
    done
}

bramble_built() {
    shasum -a 256 "$3" | cut -c1-64 > "$1/$2.built"
}

bramble_man() {
    _man=$1/usr/share/man
    shift
    for _p in "$@"; do
        _to=${_p##*=}
        [ "$_to" != "$_p" ] || _to=${_p##*/}
        _sec=${_to##*.}
        mkdir -p "$_man/man$_sec"
        # The man pages stay readable to all, but a copy over an old one has to be allowed to replace
        # it: a port that runs twice must not fail on its own read-only file from last time.
        rm -f "$_man/man$_sec/$_to"
        cp "${_p%=*}" "$_man/man$_sec/$_to"
    done
}

bramble_man_alias() {
    _man=$1/usr/share/man
    _page=$2
    _sec=${_page##*.}
    shift 2
    for _a in "$@"; do
        printf '.so man%s/%s\n' "$_sec" "$_page" > "$_man/man$_sec/$_a.$_sec"
    done
}
