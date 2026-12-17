#!/bin/sh
# The stage 3 gate in one command, on a private copy of the tree.
#
#   scripts/wyse-stage3-gate.sh                 sync, build, boot, table
#   scripts/wyse-stage3-gate.sh --no-sync       run what is already built
#   scripts/wyse-stage3-gate.sh --only chello,csock
#   scripts/wyse-stage3-gate.sh --replay /tmp/s3g2/build/wyse/stage3.log
#   COPY=/tmp/s3g3 LOGS=/tmp/s3g3-logs scripts/wyse-stage3-gate.sh
#
# Everything after the options goes to scripts/wyse-stage3-test.py, so
# `--boot-timeout 600` and `--image-at 0x7f8000010000` work as expected.
#
# The copy is made with rsync from the shared tree, without target/, build/,
# tools/**/target/ or tools/fs-host/part/, and it gets build/x86_64/vdso.bin and
# build/x86_64/ports/usr back by hand, because the kernel includes the first and the
# usbstick rule packs the second. Build there and boot there: the shared target/wyse
# lock and the shared build/wyse/stick.img belong to everybody else too. The shared
# tree is only ever read.
#
# QEMU is bounded twice: by the gate's own per-program budgets, and by BUDGET here.
# The trap at the end kills any QEMU still holding this copy's stick.
set -eu
set -o pipefail

SRC=${SRC:-$HOME/Kod/bramble}
COPY=${COPY:-/tmp/s3g2}
LOGS=${LOGS:-/tmp/s3g2-logs}
BUDGET=${BUDGET:-3600}
SYNC=1
REPLAY=""
ONLY=""
EXTRA=""

while [ $# -gt 0 ]; do
  case "$1" in
    --no-sync) SYNC=0; shift ;;
    --only) ONLY=$2; shift 2 ;;
    --replay) REPLAY=$2; shift 2 ;;
    *) EXTRA="$EXTRA $1"; shift ;;
  esac
done

began=$(date +%s)
say() { printf '%s %s\n' "$(date +%H:%M:%S)" "$*"; }

if [ -n "$REPLAY" ]; then
  # Parsing only: re-read a serial log another run captured, and print the crash
  # rows the way the gate would have printed them live. Boots nothing.
  ELFDIR=${ELFDIR:-$COPY/build/linux}
  [ -f "$COPY/scripts/wyse-stage3-test.py" ] || { echo "no synced copy of the harness in $COPY; run without --no-sync"; exit 2; }
  say "replaying $REPLAY against $ELFDIR"
  exec python3 -I "$COPY/scripts/wyse-stage3-test.py" --from-log "$REPLAY" \
    --elf-dir "$ELFDIR" $EXTRA
fi

sync_copy() {
  mkdir -p "$COPY" "$LOGS"
  say "syncing $SRC -> $COPY"
  rsync -a \
    --exclude 'target/' --exclude 'build/' --exclude 'tools/fs-host/part/' \
    --exclude '.git/' --exclude '.bramble/' --exclude '*.o' \
    "$SRC/" "$COPY/"
  # Two build/ inputs the exclude above drops, and the gate cannot do without.
  mkdir -p "$COPY/build/x86_64/ports" "$COPY/build/wyse" "$COPY/build/linux"
  [ -f "$COPY/build/x86_64/vdso.bin" ] \
    || cp "$SRC/build/x86_64/vdso.bin" "$COPY/build/x86_64/vdso.bin"
  [ -d "$COPY/build/x86_64/ports/usr" ] \
    || cp -R "$SRC/build/x86_64/ports/usr" "$COPY/build/x86_64/ports/usr"
}

[ "$SYNC" = 1 ] && sync_copy
mkdir -p "$COPY" "$LOGS"

cleanup() {
  pkill -f "$COPY/build/wyse/stage3-stick.img" 2>/dev/null || true
  ended=$(date +%s)
  say "wall time $((ended - began)) s"
}
trap cleanup EXIT

say "building and running the gate in $COPY (budget $BUDGET s)"
set +e
timeout -k 60 "$BUDGET" make --no-print-directory -C "$COPY" BOARD=wyse test-stage3 \
  SMP="${SMP:-4}" STAGE3_ONLY="$ONLY" STAGE3_EXTRA="$EXTRA" 2>&1 | tee "$LOGS/gate.out"
gate=$?
set -e
cp "$COPY/build/wyse/stage3.log" "$LOGS/stage3.log" 2>/dev/null || true
grep -E "^(stage 3 gate:|summary:|\s+shell reachable)" "$LOGS/gate.out" || true
say "gate exit $gate; serial log $LOGS/stage3.log"
exit "$gate"
