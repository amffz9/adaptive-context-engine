---
name: "ace-code-navigation"
description: "Use when a repository has the `ace` CLI installed and the task involves exploring code, locating definitions, tracing references, or reading only the parts of files needed to complete coding work. Prefer this over broad file reads for supported source files."
---

# ACE Code Navigation

Use `ace` as the default navigation tool for supported code files. The goal is to keep context small and only read implementations when needed.

## Quick start

- Check availability with `ace stats` or `ace --help` if you are unsure the command is installed.
- Use `ace search <name>` for definitions.
- Use `ace refs <name>` to find importers and callers.
- Use `ace inspect <file>` for signatures.
- Escalate to `ace inspect <file> --level L2 --symbols a,b` for targeted bodies.
- Use `ace inspect <file> --level L3` only when the full file is genuinely needed.

## Default workflow

1. Scout the area with `ace ls <dir>` or `ace stats` if the project is unfamiliar.
2. Find likely definitions with `ace search <symbol-or-term>`.
3. Inspect candidate files at the default level before opening implementations.
4. Use `ace refs <symbol>` before reading callers.
5. Read only the specific symbol bodies you need with `--level L2 --symbols`.

## Level guidance

- `L0`: quick inventory of symbols in a file
- `L1`: signatures only; default and preferred starting point
- `L2`: full source for named symbols only
- `L3`: full file; use sparingly

## When not to use ACE

- Markdown, JSON, YAML, and other unsupported formats
- Binary or generated files
- Cases where `ace` returns no useful data or the task needs exact full-file text

## Notes

- ACE usually scopes itself to the nearest Git repo root.
- Use `--root <path>` or `ACE_ROOT` to override root detection.
- If the repo has a `CLAUDE.md` or `AGENTS.md` with ACE-specific instructions, follow that file over this general skill.
