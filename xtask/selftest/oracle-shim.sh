#!/usr/bin/env bash
# Stands in for the Rust build by running the Node oracle, so the parity harness can be tested
# against itself. ACE_SHIM_PERTURB=1 corrupts the first function symbol it prints, to prove the
# harness notices a difference.
#
# Deviation stages (B1, B2, C): ACE_SHIM_PERTURB=deviation corrupts output only when every
# deviation is active (ACE_COMPAT unset), as a registered deviation would; ACE_SHIM_FIRE=<id> then
# appends that deviation to ACE_DEVIATION_TRACE as fired for every dumped file (or `-` for a
# command). Expected: clean and `deviation` with a fire pass; `deviation` without a fire fails
# Stage B1 (unexplained); `1` fails Stage A.
#
# Embeddings stage: ACE_SHIM_PERTURB=similarity changes the first `denseSimilarity` of every
# hybrid or dense query result (only when ACE_EMBEDDER is set), so Stage A must report the
# hybrid:/dense: rows. A self-test (corpus: the q1 fixture of
# plans/rust-port/contracts/examples/query/lexical-q1.json, materialised in a scratch directory):
#   cargo xtask parity <q1> --name q1 --workloads xtask/selftest/workloads-q1.json \
#     --rust-cmd xtask/selftest/oracle-shim.sh                       # parity: no differences
#   ACE_SHIM_PERTURB=similarity cargo xtask parity ...  (same args)  # embeddings differences, exit 1
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
dumping=0
if [ "${1:-}" = debug ] && [ "${2:-}" = dump-index ]; then
  dumping=1
  out=$(node "$repo/scripts/dump-index.mjs" "$4" --index-dir "$ACE_INDEX_DIR")
else
  out=$(node "$repo/dist/cli.js" "$@") || status=$?
fi
perturb=0
case "${ACE_SHIM_PERTURB:-}" in
  1) perturb=1 ;;
  deviation) [ -z "${ACE_COMPAT:-}" ] && perturb=1 ;;
  similarity)
    if [ -n "${ACE_EMBEDDER:-}" ]; then
      out=$(printf '%s\n' "$out" | sed '0,/"denseSimilarity": *[-0-9.e+]*/s//"denseSimilarity": 0.123456789/')
    fi
    ;;
esac
if [ "$perturb" = 1 ]; then
  out=$(printf '%s\n' "$out" | sed '0,/"kind": *"function"/s//"kind":"method"/')
  if [ -n "${ACE_SHIM_FIRE:-}" ] && [ -n "${ACE_DEVIATION_TRACE:-}" ]; then
    if [ "$dumping" = 1 ]; then
      printf '%s\n' "$out" | sed -n 's/^{"path": *"\([^"]*\)".*/{"deviation":"'"$ACE_SHIM_FIRE"'","path":"\1"}/p' >>"$ACE_DEVIATION_TRACE"
    else
      printf '{"deviation":"%s","path":"-"}\n' "$ACE_SHIM_FIRE" >>"$ACE_DEVIATION_TRACE"
    fi
  fi
fi
printf '%s\n' "$out"
exit "${status:-0}"
