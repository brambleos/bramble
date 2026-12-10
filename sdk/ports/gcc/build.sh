#!/bin/sh
set -eu
OUT=$1
PORT=$(cd "$(dirname "$0")" && pwd)
IMAGE=alpine@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
mkdir -p "$OUT/dl"
cd "$OUT/dl"
while read -r sum file url; do
    if [ ! -f "$file" ]; then
        curl -fL --max-time 1200 -o "$file.part" "$url"
        mv "$file.part" "$file"
    fi
    echo "$sum  $file" | shasum -a 256 -c - > /dev/null || { echo "$file does not match its pinned SHA-256"; rm -f "$file"; exit 1; }
done < "$PORT/sources"
docker run --rm -v bramble-gcc-src:/src -v "$OUT:/work" -v "$PORT:/port:ro" "$IMAGE" sh /port/inside.sh
