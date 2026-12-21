# The network ports build into packages of files rather than apps, so they share the packing steps
# here. PORT_ARCH comes from lib.sh, which every one of them reads before this file.
bramble_net_strip() {
    bramble_strip
}

# bramble_net_program <file> <stage-dir> <package name> <version> [permissions] [install as]
# The program usually lands under the package name; a port that has to install it under a different
# file name passes it last, because the package name may not hold a dot but the file may.
bramble_net_program() {
    file -b "$1" | grep -q "$PORT_FILE_ARCH.*static" || { echo "!! $1 is not a static $PORT_ARCH program" >&2; exit 1; }
    inst=${6:-$3}
    mkdir -p "$2/usr/bin"
    "$(bramble_net_strip)" --strip-all -o "$2/usr/bin/.strip.tmp" "$1"
    "$pack" "$2/usr/bin/.strip.tmp" "$2/usr/bin/$inst" --name "$3" --version "$4" \
        --permissions "${5:-home,drives,network}" --launchpad no --stack 2M >/dev/null
    rm -f "$2/usr/bin/.strip.tmp"
    chmod 755 "$2/usr/bin/$inst"
}

bramble_net_package() {
    if grep -rlF "$HOME" "$1" >/dev/null 2>&1; then
        echo "!! build paths leaked into $(grep -rlF "$HOME" "$1" | head -3)" >&2
        exit 1
    fi
    find "$1" -type f -exec chmod go-w {} +
    "$pack" --kind files "$1" "$2/$3.pkg" --name "$3" --version "$4" ${5:+--depends "$5"} >/dev/null
    echo "$4" > "$2/$3.version"
    echo "built $2/$3.pkg ($4)"
}
