# ACE under agent sandboxes

Read this after an `ace` command failed to write ACE's cache and you reran it unsandboxed. It explains the cause and gives the exact settings change to propose.

## Why it happens

ACE keeps everything per user, outside the repository:

| Path | Holds | Access needed |
|---|---|---|
| `~/.cache/ace/indexes/<hash>/` | one SQLite index per repository root | read and write, every command |
| `~/.cache/ace/models/` | the embedding model | read; write for `ace embed`'s first download |

With `XDG_CACHE_HOME` set, the base is `$XDG_CACHE_HOME/ace`. On Windows it is `%LOCALAPPDATA%\ace`.

Every command, including `search`, `refs`, and `inspect`, opens the index read-write and refreshes any files that changed, so a sandbox that only allows writes inside the workspace blocks all of them.

## What the errors mean

| Error | Cause |
|---|---|
| `[ace] error: Permission denied (os error 13)` or `Operation not permitted (os error 1)` | the cache directory for this repository cannot be created or its `root.json` cannot be written |
| `sqlite: unable to open database file` | the index exists, but the sandbox blocks opening it or its WAL files |
| `sqlite: attempt to write a readonly database` | the index opened read-only and source files changed since the last index |

The first form does not name a path. If nothing else in the command could have been denied, the cache is the cause.

None of these mean ACE or the index is broken.

## Recover now

- **Claude Code:** rerun the identical command with `dangerouslyDisableSandbox: true`. The user sees a prompt titled "Bash command (unsandboxed)" unless their mode auto-approves it.
- **Codex:** rerun with an escalated-permissions request. Justification: "ace needs to write its index cache under ~/.cache/ace".
- **No escalation available or it was declined:** run with `ACE_INDEX_DIR` and `ACE_MODEL_CACHE` pointing at a writable directory such as `$TMPDIR/ace`. This builds a fresh index there, which is slow on a large repository, so use it only as a last resort and say so.

## Propose the permanent fix

After the task result is delivered, make the proposal once. It has four parts, in this order:

1. One sentence on the cause: `ace` keeps its index in `~/.cache/ace`, which the sandbox does not allow writes to.
2. What you did this time: ran it unsandboxed.
3. The snippet for the user's harness, with the file it goes in.
4. An offer to apply it. Edit a settings file only after the user says yes.

Settings files belong to the user. Do not add `allowWrite`, `writable_roots`, or `.ace.json` entries on your own initiative.

### Claude Code

File: `~/.claude/settings.json` for every project, or `.claude/settings.json` in the repository for this one. Arrays under `sandbox` merge across scopes, so adding to an existing block is enough.

```json
{
  "sandbox": {
    "filesystem": {
      "allowWrite": ["~/.cache/ace"]
    }
  }
}
```

- This makes every `ace` command work. `~` is accepted. With `XDG_CACHE_HOME` set, use `$XDG_CACHE_HOME/ace` expanded to its real path.
- The user can confirm the result in `/sandbox` under the Config tab.

### Codex

File: `~/.codex/config.toml` for every project, or `.codex/config.toml` in a trusted repository.

```toml
sandbox_mode = "workspace-write"

[sandbox_workspace_write]
writable_roots = ["/Users/<user>/.cache/ace"]
```

Use the absolute path; tilde expansion is not documented for `writable_roots`. `ace cache list --json` prints `indexPath` values that show the real base directory.

### Windows

The cache is `%LOCALAPPDATA%\ace`. Claude Code runs commands unsandboxed on native Windows, so this only arises under WSL2, where the Linux paths above apply to the WSL home directory.

### Alternative: a daemon outside the sandbox

The optional daemon (`ACE_DAEMON=1`, off by default) keeps its index and models open and serves sandboxed `ace` commands over a local socket. Configuring the MCP server (`claude mcp add ace -- ace mcp`) is the config-free route to a full-access one: the host starts `ace mcp` outside the Bash sandbox, so the daemon it starts can write the cache and read the models, and a sandboxed `ace` in a Bash call only has to connect. A daemon serves with the reach it was born with; `ace daemon status` shows what it could not reach, and `ace daemon stop` followed by a command outside the sandbox replaces it. Where the sandbox also blocks sockets (Codex on Linux with network off) the command runs one-shot and prints an `[ace] blocked:` line, so the settings above still apply.

### Alternative: keep the index in the repository

Adding `{ "indexDir": "." }` to `.ace.json` in the repository root stores the index at `<root>/.ace/ace.db`. That works in any sandbox without settings changes, but puts a multi-megabyte SQLite file in the checkout (the `.ace/` directory ignores itself in git, so no `.gitignore` edit is needed) and removes the repository from `ace cache list`/`prune`. Offer it as the alternative; it is the user's choice.

## Do not

- Delete, move, or chmod anything under `~/.cache/ace`.
- Edit settings files, `.ace.json`, or `.gitignore` before the user agrees.
- Switch to grep or whole-file reads because of a cache permission error.
- Retry the sandboxed command more than once hoping it changes.
