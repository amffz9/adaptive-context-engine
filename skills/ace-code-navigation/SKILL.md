---
name: "ace-code-navigation"
description: "Use when a repository has the `ace` CLI installed and the task involves exploring code, locating definitions, tracing references, or reading only the parts of files needed to complete coding work. Prefer this over broad file reads for supported source files."
---

# ACE Code Navigation

Use `ace` as the default navigation tool for supported code files. The goal is to keep context small and only read implementations when needed.

## Quick start

- Check availability with `ace stats` or `ace --help` if you are unsure the command is installed.
- Use `ace query <concept>` when you know the behavior but not the symbol name yet.
- Use `ace locate <path-fragment>` when you know or suspect a file path or basename.
- Use `ace search <name>` for definitions when you know the identifier.
- Use `ace refs <name>` to find definitions, imports, exports, and usages.
- Use `ace ls --tree` for a full recursive project structure with token counts.
- Use `ace inspect <file>` for signatures.
- Escalate to `ace inspect <file> --level L2 --symbol a --symbol b` for targeted bodies.
- Use `--kinds` when you want only certain symbol classes such as `class`, `method`, `property`, `constant`, `function`, or `variable`.
- Use `--from <path>` to bias `locate`, `search`, `refs`, and `query` toward the area you are already working in.
- Use `--json` for machine-readable output and `--quiet` when stderr noise would hurt the agent loop.
- Use `ace inspect <file> --level L3` only when the full file is genuinely needed.

## Default workflow

1. Scout the area with `ace ls <dir>` or `ace ls --tree` if the project is unfamiliar.
2. Use `ace query <concept>` when the agent only knows the intent or behavior.
3. Use `ace locate <path-fragment>` when the agent is looking for a file rather than a symbol.
4. Use `ace search <symbol-or-term>` when the likely identifier is known.
5. Inspect candidate files at the default level before opening implementations.
6. Use `ace refs <symbol>` before reading callers or neighboring modules.
7. Read only the specific symbol bodies you need with `--level L2 --symbol`.
8. Narrow noisy output with `--kinds` before escalating to broader reads.

## Level guidance

- `L0`: quick inventory of symbols in a file
- `L1`: signatures only; default and preferred starting point
- `L2`: full source for named symbols plus attached leading docs/comments
- `L3`: full file; use sparingly

## When not to use ACE

- Markdown, JSON, YAML, and other unsupported formats
- Binary or generated files
- Cases where `ace` returns no useful data or the task needs exact full-file text

## Notes

- ACE usually scopes itself to the nearest Git repo root.
- Use `--root <path>` or `ACE_ROOT` to override root detection.
- ACE can index functions, classes, methods, constants, globals, and class properties depending on the language grammar.
- If you are unsure which flags are available in the installed version, run `ace --help`.
- Prefer text output for ad hoc exploration and `--json` only when another tool or agent needs a stable contract.
- If the repo has a `CLAUDE.md` or `AGENTS.md` with ACE-specific instructions, follow that file over this general skill.
