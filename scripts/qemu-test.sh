#!/usr/bin/env bash
set -u
seconds=$1
shift
"$@" <&0 &
pid=$!
(
    sleep "$seconds"
    if kill -0 "$pid" 2>/dev/null; then
        echo "test timed out after ${seconds}s" >&2
        kill -TERM "$pid" 2>/dev/null
        sleep 2
        kill -KILL "$pid" 2>/dev/null
    fi
) &
watcher=$!
wait "$pid"
status=$?
kill "$watcher" 2>/dev/null
wait "$watcher" 2>/dev/null
exit "$status"
