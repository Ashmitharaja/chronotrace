#!/usr/bin/env bash
# End-to-end CLI timings with hyperfine. Writes bench-results/hyperfine.{json,md}.
# Usage: scripts/hyperfine.sh [path/to/ctrace]
set -euo pipefail
CT=${1:-target/release/ctrace}
OUT=bench-results
mkdir -p "$OUT"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
"$CT" gen -o "$TMP/run.jsonl" --turns 200 --seed 7 >/dev/null
"$CT" import "$TMP/run.jsonl" -o "$TMP/run.ctrace" >/dev/null
N=$("$CT" info "$TMP/run.ctrace" --json | sed -n 's/.*"events": *\([0-9]*\).*/\1/p' | head -1)
hyperfine --warmup 5 --min-runs 30 --export-json "$OUT/hyperfine.json" --export-markdown "$OUT/hyperfine.md" \
  -n version "$CT version" \
  -n info "$CT info $TMP/run.ctrace" \
  -n verify "$CT verify $TMP/run.ctrace" \
  -n show-last "$CT show $TMP/run.ctrace --step $((N - 1))" \
  -n fork-half "$CT fork $TMP/run.ctrace --at $((N / 2)) -o $TMP/fork.ctrace" \
  -n export-jsonl "$CT export $TMP/run.ctrace -o $TMP/out.jsonl" \
  -n stats-exact "$CT stats $TMP/run.ctrace"
echo "wrote $OUT/hyperfine.json and $OUT/hyperfine.md"
