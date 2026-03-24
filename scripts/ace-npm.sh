#!/usr/bin/env bash

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

export CXXFLAGS="${CXXFLAGS:--std=c++20}"

usage() {
  cat <<'EOF'
Usage: ./scripts/ace-npm.sh <command> [args...]

Commands:
  install    npm install with the flags this repo needs
  ci         npm ci with the flags this repo needs
  build      npm run build
  test       build, then run the repo test suite
  dev        npm run dev
  start      npm run start
  link       npm link after a successful build
  all        install, build, then link
EOF
}

cmd="${1:-all}"
shift || true

case "$cmd" in
  install)
    npm install --legacy-peer-deps "$@"
    ;;
  ci)
    npm ci --legacy-peer-deps "$@"
    ;;
  build)
    npm run --silent build:raw -- "$@"
    ;;
  test)
    npm run --silent build:raw
    npm run --silent test:raw -- "$@"
    ;;
  dev)
    npm run --silent dev:raw -- "$@"
    ;;
  start)
    npm run --silent start:raw -- "$@"
    ;;
  link)
    npm run --silent build:raw
    npm link "$@"
    ;;
  all)
    npm install --legacy-peer-deps "$@"
    npm run --silent build:raw
    npm link
    ;;
  *)
    usage
    exit 1
    ;;
esac
