#!/usr/bin/env bash
# Stands in for the Rust build by running the Node oracle, so the parity harness can be tested
# against itself. ACE_SHIM_PERTURB=1 corrupts the first function
# symbol it prints, to prove the harness notices a difference.
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
if [ "${1:-}" = debug ] && [ "${2:-}" = dump-index ]; then
  out=$(node "$repo/scripts/dump-index.mjs" "$4" --index-dir "$ACE_INDEX_DIR")
else
  out=$(node "$repo/dist/cli.js" "$@") || status=$?
fi
if [ "${ACE_SHIM_PERTURB:-}" = 1 ]; then
  out=$(printf '%s\n' "$out" | sed '0,/"kind": *"function"/s//"kind":"method"/')
fi
printf '%s\n' "$out"
exit "${status:-0}"
