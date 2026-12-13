#!/bin/sh
# Rebuild the package index on the repository host from what is already there.
#
# This is deliberately not scripts/build-repo.sh. That script builds every app named in
# sdk/packages.txt, and on this host two things go wrong: an app whose pool copy exists gets
# re-indexed from the pool file, but an app that has never been published gets built from source,
# which publishes packages someone was holding back, and rebuilding an SDK app that is already in
# the pool produces a different binary and pkgrepo then refuses it. Re-publishing the index after
# copying a port over should not compile anything at all.
#
# So: for each name in packages.txt, use prebuilt/NAME.app when it is there (that is how ports
# arrive), otherwise use the newest copy already in the pool, otherwise say the name is skipped.
# Nothing is built, nothing is downloaded, and the summaries come from packages.txt.
#
#   B=/media/drive3/bramble sh repo-index.sh
set -eu
B=${B:-/media/drive3/bramble}
cd "$B/src"
info=
if [ -f sdk/package-info.txt ]; then
    info=sdk/package-info.txt
fi
: > "$B/build/recipes.new"
grep -v '^#' sdk/packages.txt | while read -r name summary; do
    [ -n "$name" ] || continue
    if [ -f "$B/prebuilt/$name.app" ] && [ -f "$B/prebuilt/$name.version" ]; then
        version=$(cat "$B/prebuilt/$name.version")
        printf '%s %s %s %s\n' "$name" "$version" "$B/prebuilt/$name.app" "$summary" >> "$B/build/recipes.new"
    elif ls "$B/repo/pool/$name-"*.app >/dev/null 2>&1; then
        file=$(ls "$B/repo/pool/$name-"*.app | sort -V | tail -1)
        version=$(basename "$file" .app)
        version=${version#"$name"-}
        printf '%s %s %s %s\n' "$name" "$version" "$file" "$summary" >> "$B/build/recipes.new"
    else
        echo "skip $name: not in prebuilt/ and nothing in the pool yet" >&2
    fi
done
mv "$B/build/recipes.new" "$B/build/recipes"
python3 -I pkgrepo.py build "$B/build/recipes" "$B/repo" "$B/keys/repo.key" ${info:+--info "$info"}
chmod -R a+rX "$B/repo"
if [ -d "$B/logs" ]; then
    printf '== %s UTC re-indexed from prebuilt/ and the existing pool\n' "$(date -u '+%Y-%m-%d %H:%M:%S')" \
        >> "$B/logs/build.log"
fi
grep -c '^package' "$B/repo/index" | xargs echo "packages in the index:"
grep -c '^package' "$B/repo/pool/index-large" | xargs echo "packages over 64 MiB in pool/index-large:"
