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

## Skip ACE for

Markdown, JSON, YAML, and other unsupported formats; binary or generated files; cases where `ace` returns nothing useful.

## Notes

- If the repo's CLAUDE.md/AGENTS.md has ACE-specific instructions, follow those over this skill.
