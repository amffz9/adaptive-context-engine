---
name: "ace-code-navigation"
description: "Use when a repository has the `ace` CLI installed and the task involves exploring code, locating definitions, tracing references, or reading only the parts of files needed to complete coding work. Also use when an `ace` command fails with Permission denied (os error 13), Operation not permitted, unable to open database file, or attempt to write a readonly database."
---

# ACE Code Navigation

Use `ace` as the default navigation tool for supported code files instead of broad file reads. Check availability with `ace stats` or `ace --help`.

## Workflow

1. Unfamiliar area: `ace ls <dir>` or `ace ls --tree`.
2. Know the concept but not the name: `ace query <concept>`.
3. Know the file path/basename: `ace locate <path-fragment>`.
4. Know the identifier: `ace search <name>`.
5. Need callers/imports/exports: `ace refs <name>`.
6. Inspect candidates at the default level (`ace inspect <file>` = L1 signatures) before opening implementations. Use `--level L0` for just a symbol inventory. Several candidates go in one call: `ace inspect a.ts b.ts c.ts`, or `ace locate <fragment> --quiet | ace inspect -`.
7. Need an implementation: `ace inspect <file> --level L2 --symbol a --symbol b`.
8. Only read the whole file (`--level L3`) when genuinely necessary.

## Flags

- `--kinds class,method,property,constant,function,variable` narrows noisy output.
- `--from <path>` biases `locate`/`search`/`refs`/`query` toward your current area.
- `ace grep <text> --count` (counts per file) or `--compact` (no enclosing definitions) for texts with many hits.
- `--json` for machine-readable output; `--quiet` to suppress stderr noise.
- `--root <path>` or `ACE_ROOT` overrides git-root auto-detection.

## Blocked by a sandbox

An `ace` command that fails with `[ace] error: Permission denied (os error 13)`, `Operation not permitted (os error 1)`, `sqlite: unable to open database file`, or `sqlite: attempt to write a readonly database` has hit the sandbox's write policy on ACE's cache, `~/.cache/ace` (or `%LOCALAPPDATA%\ace`). The message may not name the path. The index is fine. Every `ace` command, read-only ones included, writes to that cache, and writing it is not a change to the repository.

1. Rerun the same command with the harness's unsandboxed retry: `dangerouslyDisableSandbox` in Claude Code, an escalated-permissions request in Codex. Say that `ace` needs to write its index cache. One retry, same command.
2. Finish the task with `ace`. Do not substitute grep or whole-file reads, and do not delete or move the cache.
3. If the project has the ace MCP server configured and the daemon on (`ACE_DAEMON=1`), the daemon `ace mcp` starts runs outside the sandbox and a sandboxed `ace` only has to connect to it; `ace daemon status` shows whether one is up and what it was blocked from. Without a daemon the command runs one-shot, which is the case that needs the retry above.
4. Then read `references/sandbox-setup.md` in this skill's directory and make the settings proposal it specifies, so the user can stop the prompts for good.

An `[ace] blocked:` line (reading the model cache, starting a daemon) is not a failure: the command still answered, and the line says what ace did and what to do. `index in use by the ace daemon (...); nothing was deleted` comes from `ace cache clear`, `prune` or `uninit` while a daemon or `ace mcp` has the index open; stop it (`ace daemon stop`) or end that process, do not delete the index files by hand.

## Skip ACE for

Markdown, JSON, YAML, and other unsupported formats; binary or generated files; cases where `ace` returns nothing useful.

## Notes

- If the repo's CLAUDE.md/AGENTS.md has ACE-specific instructions, follow those over this skill.
