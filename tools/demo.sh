#!/bin/sh
# Record a launch-speed demo: opens sample.md and the whole Bible a few times while
# gpu-screen-recorder records the screen. Each launch prints its first-frame time.
# Output: ~/Videos/mded-launch-demo.mp4
set -eu
cd "$(dirname "$0")/.."
bin=${MDED:-target/release/quire}
out=${1:-$HOME/Videos/mded-launch-demo.mp4}
mkdir -p "$(dirname "$out")"
gpu-screen-recorder -w "${MONITOR:-$(gpu-screen-recorder --list-monitors 2>/dev/null | head -1 | cut -d"|" -f1)}" -f 60 -o "$out" >/dev/null 2>&1 &
rec=$!
sleep 2
for f in sample.md bible.md sample.md bible.md; do
    printf '\n$ mded %s   (%s)\n' "$f" "$(du -h "$f" | cut -f1)"
    MDED_TRACE=1 "$bin" "$f" 2>&1 | grep --line-buffered 'trace commit' &
    sleep 1.8
    pkill -x quire || true
    sleep 0.7
done
sleep 1
kill -INT "$rec"
wait "$rec" 2>/dev/null || true
echo "saved $out"
