#!/usr/bin/env bash
# Sync ace-code-navigation skill from project source to global locations.
# Intended as a pre-commit hook or manual sync step.

set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null || dirname "$(dirname "$0")")"
SRC="$REPO_ROOT/skills/ace-code-navigation"

if [ ! -d "$SRC" ]; then
  echo "[sync-skills] Source not found: $SRC" >&2
  exit 0
fi

TARGETS=(
  "$HOME/.claude/skills/ace-code-navigation"
  "$HOME/.codex/skills/ace-code-navigation"
)

for target in "${TARGETS[@]}"; do
  mkdir -p "$target"
  # Use cp -f to overwrite even if hard-linked; skip errors for identical files
  cp -f "$SRC/SKILL.md" "$target/SKILL.md" 2>/dev/null || true
  if [ -d "$SRC/agents" ]; then
    mkdir -p "$target/agents"
    cp -f "$SRC/agents/"* "$target/agents/" 2>/dev/null || true
  fi
  echo "[sync-skills] Updated $target"
done
