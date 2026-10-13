---
name: "ace-code-navigation"
description: "Use when a repository has the `ace` CLI installed and the task involves exploring code, locating definitions, tracing references, or reading only the parts of files needed to complete coding work. Prefer this over broad file reads for supported source files."
---

# ACE Code Navigation

Use `ace` as the default navigation tool for supported code files instead of broad file reads. Check availability with `ace stats` or `ace --help`.

## Workflow

1. Unfamiliar area: `ace ls <dir>` or `ace ls --tree`.
2. Know the concept but not the name: `ace query <concept>`.
3. Know the file path/basename: `ace locate <path-fragment>`.
4. Know the identifier: `ace search <name>`.
5. Need callers/imports/exports: `ace refs <name>`.
6. Inspect candidates at the default level (`ace inspect <file>` = L1 signatures) before opening implementations. Use `--level L0` for just a symbol inventory.
7. Need an implementation: `ace inspect <file> --level L2 --symbol a --symbol b`.
8. Only read the whole file (`--level L3`) when genuinely necessary.

## Flags

- `--kinds class,method,property,constant,function,variable` narrows noisy output.
- `--from <path>` biases `locate`/`search`/`refs`/`query` toward your current area.
- `--json` for machine-readable output; `--quiet` to suppress stderr noise.
- `--root <path>` or `ACE_ROOT` overrides git-root auto-detection.

## Sandboxes: allow ACE's cache directory

ACE keeps its index outside the repository, so a sandbox that only allows writes inside the workspace blocks it. Every `ace` command, including read-only ones like `search` and `inspect`, needs write access to:

- `~/.cache/ace/` on macOS and Linux (`$XDG_CACHE_HOME/ace/indexes` when `XDG_CACHE_HOME` is set), which holds `indexes/` (SQLite), `models/` (embedding model), and `run/` (daemon socket).
- `%LOCALAPPDATA%\ace\` on Windows.

A blocked cache shows up as `EACCES`, `EPERM`, `operation not permitted`, `SQLITE_READONLY`, `SQLITE_CANTOPEN`, or `attempt to write a readonly database`, naming a path under that directory. It does not mean ACE is broken or the repo is unindexed:

1. Rerun the same `ace` command with sandbox escalation or approval (for example Codex's escalated-permissions request, or Claude Code's sandbox override), saying it needs to write ACE's index cache.
2. Do not switch to grep or whole-file reads because of this error, and do not delete or move the cache.
3. If escalation is unavailable, set `ACE_INDEX_DIR` and `ACE_MODEL_CACHE` to a writable directory (such as the session's temp dir) as a last resort. That builds a fresh index there, which takes a while on a large repo.

To stop the prompts, the user can add the absolute path of `~/.cache/ace` to the sandbox's writable paths: `sandbox.filesystem.allowWrite` in Claude Code's `settings.json`, or `writable_roots` under `[sandbox_workspace_write]` in Codex's `~/.codex/config.toml`. Alternatively, `"indexDir": "."` in the repository's `.ace.json` keeps the index inside the workspace; that is the user's choice, so do not add it yourself.

## Skip ACE for

Markdown, JSON, YAML, and other unsupported formats; binary or generated files; cases where `ace` returns nothing useful.

## Notes

- If the repo's CLAUDE.md/AGENTS.md has ACE-specific instructions, follow those over this skill.
