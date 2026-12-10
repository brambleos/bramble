#!/bin/sh
set -eu

work=$(CDPATH= cd -- "$1" && pwd -P)
pages=$(CDPATH= cd -- "$2" && pwd -P)
man=$work/usr/share/man
makewhatis=$work/mandoc-host/makewhatis
list=$work/mandoc-pages.list

[ -x "$makewhatis" ] || { echo "!! no $makewhatis: build the mandoc port first" >&2; exit 1; }
mkdir -p "$man"
if [ -f "$list" ]; then
    while read -r f; do
        rm -f "$man/$f"
    done < "$list"
fi
(cd "$pages" && find . -type f -name '*.[0-9]' | sed 's|^\./||' | sort) > "$list"
while read -r f; do
    mkdir -p "$man/$(dirname "$f")"
    cp "$pages/$f" "$man/$f"
done < "$list"
"$work/mandoc-host/mandoc" -T lint -W warning $(sed "s|^|$man/|" "$list") \
    || { echo "!! the pages in $pages have mistakes" >&2; exit 1; }
rm -f "$man/mandoc.db"
"$makewhatis" "$man"
[ -s "$man/mandoc.db" ] || { echo "!! makewhatis wrote no $man/mandoc.db" >&2; exit 1; }
echo "indexed $(find "$man" -type f -name '*.[0-9]*' | wc -l | tr -d ' ') pages in $man/mandoc.db"
