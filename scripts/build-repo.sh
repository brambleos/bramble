#!/bin/sh
set -eu
# The repository home on this host: set BRAMBLE_REPO_HOME to it.
B=${BRAMBLE_REPO_HOME:-/srv/bramble}
export RUSTUP_HOME="$B/toolchain/rustup" CARGO_HOME="$B/toolchain/cargo"
export PATH="$B/toolchain/cargo/bin:$PATH"
cd "$B/src"
info=
if [ -f sdk/package-info.txt ]; then
    info=sdk/package-info.txt
fi
mkdir -p "$B/build" "$B/logs"
exec >>"$B/logs/build.log" 2>&1
echo "== $(date -u '+%Y-%m-%d %H:%M:%S UTC') build"
cargo build -q --release --manifest-path tools/pack/Cargo.toml --target-dir "$B/build/pack"
export BRAMBLE_PACK="$B/build/pack/release/pack"
recipes="$B/build/recipes"
: >"$recipes.new"
grep -v '^#' sdk/packages.txt | while read -r name summary; do
    [ -n "$name" ] || continue
    dir="$B/src/sdk/apps/$name"
    if [ -d "$dir" ]; then
        version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$dir/Bramble.toml")
        app="$B/repo/pool/$name-$version.app"
        if [ ! -f "$app" ]; then
            (cd "$dir" && "$B/build/pack/release/bramble-app" build --release)
            app="$dir/$name.app"
        fi
    else
        app="$B/prebuilt/$name.app"
        version=$(cat "$B/prebuilt/$name.version")
    fi
    printf '%s %s %s %s\n' "$name" "$version" "$app" "$summary" >>"$recipes.new"
done
mv "$recipes.new" "$recipes"
python3 -I pkgrepo.py build "$recipes" "$B/repo" "$B/keys/repo.key" ${info:+--info "$info"}
chmod -R a+rX "$B/repo"
echo "== done"
