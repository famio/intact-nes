#!/bin/sh
# Checks that the NES core still makes the same pictures and sound, frame by frame (with input,
# and a state saved and loaded mid-run), on every NES ROM in .test-data, as when
# `check.sh --save` last ran: for changes meant only to be faster.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
GOLDEN="$ROOT/.test-data/fingerprints.txt"
FRAMES=${FRAMES:-600}
(cd "$ROOT" && cargo build -q --release -p intact-nes --example fingerprint)
BIN="$ROOT/target/release/examples/fingerprint"
now=$(mktemp)
trap 'rm -f "$now"' EXIT
export FINGERPRINT_ROOT="$ROOT/.test-data/"
list=$(mktemp)
raw=$(mktemp)
trap 'rm -f "$now" "$list" "$raw"' EXIT
find "$ROOT/.test-data/nes-test-roms" "$ROOT/.test-data/AccuracyCoin" "$ROOT/.test-data/bench" \
  -iname '*.nes' -print0 2>/dev/null | sort -z > "$list"
if [ ! -s "$list" ]; then
  echo "no ROMs: run tools/fetch-test-data.sh first" >&2
  exit 1
fi
# Outside a pipe, so a ROM that makes the core panic fails the check instead of going missing.
if ! xargs -0 -P "$(getconf _NPROCESSORS_ONLN)" -n 4 "$BIN" "$FRAMES" < "$list" > "$raw"; then
  echo "a fingerprint run failed" >&2
  exit 1
fi
sort "$raw" > "$now"
if [ "${1:-}" = --save ]; then
  cp "$now" "$GOLDEN"
  echo "saved $(wc -l < "$GOLDEN") fingerprints"
elif [ ! -f "$GOLDEN" ]; then
  echo "no $GOLDEN yet: run check.sh --save on the commit to compare against" >&2
  exit 1
elif diff "$GOLDEN" "$now"; then
  echo "all $(wc -l < "$now") ROMs as before"
else
  echo "the lines above changed" >&2
  exit 1
fi
