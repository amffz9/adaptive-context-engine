# Adaptive Context Engine (ACE)

A CLI tool that gives AI coding agents efficient, multi-level codebase
retrieval using tree-sitter AST parsing. Instead of reading entire files,
agents run `ace inspect` and get only what they need — typically saving
85–95% of context tokens.

## CLI first, MCP optional

Every AI coding agent already knows how to run shell commands. No MCP config
or manually managed server is required. The agent just runs
`ace inspect src/auth.ts` via Bash and reads stdout. Works today with
Claude Code, Cursor, Codex — anything with a terminal.

For agents that take MCP servers, `ace mcp` serves the same lookups as MCP
tools (`ace_search`, `ace_refs`, `ace_grep`, `ace_inspect`, `ace_query`,
`ace_locate`) over stdio; see [Setup with Claude Code](#setup-with-claude-code).
Each tool returns exactly what the matching command prints.

The index is cached per user, so subsequent runs only
re-parse changed files. Cold start on a 5K-file project is ~2-3 seconds.
Warm cache hit is near-instant.

## Install

```bash
git clone <this-repo>
cd adaptive-context-engine
npm run setup     # install, build, and npm link
```

Works the same on Windows, macOS, and Linux — run the commands above in
PowerShell, cmd.exe, or any POSIX shell.

`better-sqlite3` compiles a native addon if no prebuilt binary matches your
platform, so on Windows you'll need the "Desktop development with C++"
workload from [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
plus Python 3 (used by `node-gyp`). macOS and Linux need the platform's
usual C++ toolchain (Xcode Command Line Tools / `build-essential`).

To make a single file you can copy to another machine:

```bash
npm run pack:local
```

That produces `adaptive-context-engine-<version>.tgz` in the repo root. On the other
machine, install it with:

```bash
npm install -g ./adaptive-context-engine-<version>.tgz
```

Run the test suite with:

```bash
npm test
```

The [language coverage matrix](docs/language-test-coverage.md) describes the
conformance tests, supported features, and pending parser capabilities.

## Usage

```bash
# Auto-detect the nearest Git repo root
ace stats

# Scout a file (metadata + symbol names)
ace inspect src/auth/oauth.ts --level L0

# See all signatures — the DEFAULT and most useful level
ace inspect src/auth/oauth.ts

# Read specific functions only (not the whole file)
ace inspect src/auth/oauth.ts --level L2 --symbols refresh,authorize

# Or repeat --symbol to avoid packing everything into one argument
ace inspect src/auth/oauth.ts --level L2 --symbol refresh --symbol authorize

# Filter inspect output to selected symbol kinds
ace inspect src/auth/oauth.ts --kinds class,method,property

# Full file (use sparingly)
ace inspect src/auth/oauth.ts --level L3

# Find a file when you know the path or basename
ace locate oauth.ts

# Bias file lookup from your current area
ace locate handlers/index.ts --from src/auth

# Search for symbols across the codebase
ace search authenticate

# Search with a path bias from your current area
ace search authenticate --from src/auth

# Qualified names and declaration keywords work the way you would write them
ace search Component::Select     # also Component.Select, Component->Select
ace search "class Asset"         # keyword becomes a kind filter
ace search 'App\Models\Asset'

# Find likely symbols and files from a concept, not an exact identifier
ace query "refresh token flow" --from src/auth

# Keep query output to symbols only
ace query "refresh token flow" --symbols-only

# Or ask for files only when you just need a target path
ace query "refresh token flow" --files-only

# Show compact relevance details for debugging or agent tuning
ace query "refresh token flow" --explain

# Search only constants or properties
ace search token --kinds constant,property

# Find name-based candidate definitions, exports, imports, and usages,
# each with its source line and enclosing function, grouped by file
ace refs OAuthClient

# Names that merely contain the query are hidden once the exact name matched;
# --all keeps them
ace refs OAuthClient --all

# Find exact text (strings, log or error messages, comments); hits are listed
# under the definition that encloses them, shown as its line range and signature
ace grep "token expired"
ace grep "retry (after|in)" --regex --ignore-case

# Get a machine-readable envelope
ace search authenticate --json

# Suppress indexing logs on stderr
ace search authenticate --quiet

# Scout a directory
ace ls src/auth

# Recursive tree view of all subdirectories (scoped to a directory)
ace ls src --tree

# Codebase stats and token savings
ace stats

# Force full reindex
ace reindex
```

By default, ACE scopes itself to the nearest Git repo root. Use `--root`
or `ACE_ROOT` to override that when you want to target a different path.

### Persistent service

On macOS and Linux, commands that use the index (`query`, `search`, `refs`,
`locate`, `inspect`, `ls`, `stats`, `embed`, and `reindex`) automatically use a
per-user background daemon. The first such command starts it; later commands
reuse its open SQLite state and lazily loaded embedding model. Results are the
same as one-shot execution. Windows currently runs these commands in-process.

On macOS the daemon also watches each project it serves, so it re-reads only
the files that changed instead of checking every file on each command. Results
stay exact: before answering, the daemon writes a short-lived marker file
(`.ace-cookie-*`, inside `.git` when the project has one, otherwise at the
project root) and waits for its change event, which proves every earlier edit
has been seen. Directory moves, `.ace.json` and C/C++ header changes, watcher
errors, and a periodic reconcile fall back to a full check, as do projects small
enough that a full check is faster. Linux uses the full check on every command
for now. Set `ACE_FRESHNESS=strict` for one command, or `ACE_DAEMON_WATCH=0`
for the daemon (then `ace daemon stop` so it restarts), to always check every
file.

No setup is required. Use either opt-out when you need one-shot execution:

```sh
ace --no-daemon stats
ACE_NO_DAEMON=1 ace stats
```

The daemon exits after 30 minutes without requests. These commands inspect or
stop it, and foreground mode is available for debugging:

```sh
ace daemon status
ace daemon status --json
ace daemon stop
ace serve --foreground
```

Detached daemon output is appended to `~/.cache/ace/daemon.log`; the file is
truncated after it grows beyond 5 MiB. The service endpoint is normally
`~/.cache/ace/run/<config-hash>.sock` on macOS. On Linux it is
`$XDG_RUNTIME_DIR/ace/<config-hash>.sock` when `XDG_RUNTIME_DIR` is set, or the
same cache location otherwise. `ace daemon status` prints the selected
endpoint. `ACE_SOCKET` overrides its full path for unusual setups and tests;
its existing parent directory must be private to the user (mode `0700`). ACE
does not change permissions on an existing override directory.

The configuration hash separates daemons whose resolved index base, model
cache, embedder, or embedding model differs. A random token stored beside the
socket with user-only permissions authenticates every connection; the runtime
directory is also user-only. Rebuilding or upgrading ACE causes an incompatible
daemon to drain active requests and restart automatically.

A routed request may run for up to 30 minutes by default, allowing long
reindexes and embedding jobs to finish. Set `ACE_DAEMON_REQUEST_TIMEOUT_MS` to
change that response timeout. Connection and handshake attempts use a
500-millisecond timeout, while first-use auto-start retries for up to 2 seconds.

Long work is never silent, with or without the daemon: a full index that takes
more than 5 seconds (typically the first one of a large repository) prints
`[ace] indexing <root>: <done>/<total> files…` to stderr every 5 seconds, and
`ace embed` prints `Embedding <done>/<total>…` every 2 seconds. The daemon
streams these lines to the client as they happen. `--quiet` silences them;
`ACE_PROGRESS_INTERVAL_MS` changes both intervals. The root in that line is
the auto-detected Git root, which may be a whole monorepo; pass `--root` to
index only part of it.

The daemon runs commands for one project one at a time. A command that has to
wait behind another (an `ace embed`, say) waits at most 2 seconds, then prints
`[ace] daemon busy with \`ace embed\` for this project (running 1m 5s);
running without the daemon` and answers in-process. Set
`ACE_DAEMON_QUEUE_WAIT_MS` to change that wait. When a client goes away (for
example, a tool timeout kills `ace embed`), the daemon stops its work at the
next file or embedding batch; finished files and batches are kept. Abandoned
requests and requests that take 10 seconds or more are recorded in
`daemon.log`.

### Flag syntax

Value flags (`--max`, `--level`, `--root`, `--from`, `--kinds`, `--kind`,
`--symbols`, `--symbol`, `--model`, `--device`, `--dtype`, `--batch-size`,
`--write-batch-size`, `--sample-size`) accept either `--flag value` or `--flag=value`.

Boolean flags (`--json`, `--quiet`, `--exact`, `--tree`, `--explain`,
`--symbols-only`, `--files-only`, `--no-embed`, `--embed-only`, `--force`,
`--profile`) never consume the next argument as a
value — `ace ls --tree src` scopes `--tree` to `src` rather than treating
`src` as the flag's value. Use `--flag=false` to disable a boolean flag
that defaults on (e.g. `--tree=false`).

Unknown flags are a hard error (exit code 2), including under `--json`,
which still emits a valid error envelope on stdout.

## Semantic search

`ace query` is lexical (FTS over names, docs, signatures, paths) out of the box.
Run `ace embed` once per repository to add dense embeddings; after that
`ace query` automatically becomes **hybrid**: the lexical hit list and the
nearest-neighbour list from the embeddings are fused with reciprocal-rank
fusion (RRF), so concept questions ("where is the retry backoff computed")
find symbols that share no tokens with the query.

```bash
ace embed                 # embed every indexed symbol (incremental afterwards)
ace embed --force         # recompute everything
ace embed --model BAAI/bge-small-en-v1.5
ace embed --device dml    # use DirectML GPU inference on Windows
ace embed --device dml --batch-size auto --profile
ace benchmark --device dml,webgpu --dtype q8,fp16 --batch-size 32,64,128,256
ace query "retry backoff" --explain     # header shows (hybrid); lexical/dense ranks per hit
ace query "retry backoff" --no-embed    # lexical only
ace query "retry backoff" --embed-only  # dense only
ace stats                               # "Vectors: N/M symbols (model, dim ...)"
```

`ace embed` is incremental: symbols whose text is unchanged are reused from
the vector cache in `index.db`, so re-running it after edits only embeds
what changed. If fewer than half of the symbols are embedded, `ace query` stays
lexical and prints `ace: run "ace embed" to enable semantic results` on stderr
(`--quiet` silences it). `--exact` is always lexical.

### Models

Models run locally through `@huggingface/transformers` (ONNX, q8 quantized).
CPU is the default for compatibility; use `--device` to select a GPU backend.
The default model is `Snowflake/snowflake-arctic-embed-xs`.

| Model | Dims stored | Pooling | Doc prefix | Query prefix |
| --- | --- | --- | --- | --- |
| `Snowflake/snowflake-arctic-embed-xs` (default) | 384 | cls | none | `Represent this sentence for searching relevant passages: ` |
| `BAAI/bge-small-en-v1.5` | 384 | cls | none | `Represent this sentence for searching relevant passages: ` |
| `nomic-ai/nomic-embed-text-v1.5` | 256 (of 768, Matryoshka) | mean | `search_document: ` | `search_query: ` |
| `jinaai/jina-embeddings-v2-base-code` | 768 | mean | none | none |

Model precedence: `ace embed --model <name>`, then `"embedModel"` in
`.ace.json` at the project root (`{ "embedModel": "BAAI/bge-small-en-v1.5" }`),
then the `ACE_EMBED_MODEL` environment variable, then the default. Switching
models drops the old vectors and re-embeds on the next `ace embed`.

Device precedence is `--device <name>`, then `"embedDevice"` in `.ace.json`,
then `ACE_EMBED_DEVICE`, then `cpu`. Supported values are `auto`, `cpu`, `gpu`,
`webgpu`, `cuda`, `dml`, and `coreml`. `dml` is the native Windows GPU backend;
`cuda` is available with compatible Linux ONNX Runtime builds; `coreml` is for
macOS; and `webgpu` is experimental. `auto` tries available providers in
performance order with CPU fallback, while `gpu` requests GPU providers only.
The same selection is used when `ace query` embeds query text, and can be
overridden there with `--device` as well.

For example, a project-level Windows configuration can contain:

```json
{
  "embedModel": "Snowflake/snowflake-arctic-embed-xs",
  "embedDevice": "dml",
  "embedDtype": "q8",
  "embedBatchSize": "auto",
  "embedWriteBatchSize": 4096
}
```

GPU execution is most useful for a large initial or forced embedding run.
Incremental runs reuse cached vectors, and embedding one query is small enough
that GPU startup and transfer overhead may erase the inference speedup.

Precision precedence is `--dtype`, then `"embedDtype"` in `.ace.json`, then
`ACE_EMBED_DTYPE`, then `q8`. Supported values are `q8`, `fp16`, and `fp32`.
Precision is part of the vector-cache identity: switching dtype remaps every
symbol to vectors generated at that precision, while preserving the other
dtype's cache so switching back can reuse it safely.

Inference batch precedence is `--batch-size`, then `"embedBatchSize"` in
`.ace.json`, then `ACE_EMBED_BATCH_SIZE`, then `16` (the Rust CLI; the Node
implementation still defaults to `1`). On a 16-thread CPU, batch 16 embedded 2.6x
faster than 1 and 8 to 32 were within 10% of the best; much larger batches get
slower because padding grows. Use `auto` to warm up the
model, benchmark the same representative sample at 1, 64, 128, and 256, and select
the smallest batch within 3% of the fastest result. Allocation failures automatically retry at half the
selected size. ACE sorts pending texts by length before inference so each batch
needs less padding. SQLite writes are buffered independently (default 4096
vectors); configure them with `--write-batch-size`, `"embedWriteBatchSize"`, or
`ACE_EMBED_WRITE_BATCH_SIZE` (default 4096).

`--profile` adds model-load, preparation, cache, auto-tuning,
tokenization/inference, post-processing, and SQLite timings to text output.
These timings and auto-tuning trials are always included in JSON output.

`ace benchmark` compares devices, dtypes, and batch sizes on a representative
length-bucketed sample without changing stored vectors. Flags can be repeated
or comma-separated. It defaults to batches 1, 32, 64, 128, and 256 over 1024
symbols and prints the fastest successful combination.

The BGE option transparently uses the `onnx-community/bge-small-en-v1.5-ONNX`
artifact repository, which supplies the quantized Transformers.js weights.

Model files are downloaded from the Hugging Face Hub on the first
`ace embed` (about 25 MB for arctic-xs) and cached in `~/.cache/ace/models`
(override with `ACE_MODEL_CACHE`). `ace query` never downloads: if the model
is not cached it falls back to lexical search with a stderr hint.

Approximate measured costs for arctic-xs on a laptop CPU (hardware and storage
speed will vary):

| Workload | Observed cost |
| --- | --- |
| Cold embed, ~143k symbols | ~4m50s (~494 symbols/s) |
| Incremental embed, no changes | <1s |
| Added index storage | ~2.1 KiB/symbol (~296 MiB for 143k) |
| Warm hybrid query, 143k symbols | ~0.8s end to end |

The model inference for one query is only a few milliseconds; repository cache
validation and candidate loading account for most CLI latency. `ace embed`
prints `Embedding N/M…` progress on stderr (every ~2 s; hidden by `--quiet`)
and exits with code 5 (`embed_unavailable`) if the model cannot be downloaded
or loaded.

Offline / air-gapped installs: `onnxruntime-node` bundles the CPU execution
provider, so you can skip its post-install download with
`npm install --onnxruntime-node-install=skip`, then copy a populated
`ACE_MODEL_CACHE` directory from a machine that has run `ace embed`.

## Retrieval levels

| Level | What you get | Cost |
|-------|-------------|------|
| **L0** | File metadata + symbol names | ~20–50 tokens |
| **L1** | Signatures, imports, types (DEFAULT) | ~50–200 tokens |
| **L2** | Full source of named symbols plus attached docs/comments | ~100–1,000 tokens |
| **L3** | Entire file | ~500–25,000 tokens |

## Setup with Claude Code

**1. Add to your project's CLAUDE.md:**

```markdown
## Code Navigation

This project uses `ace` (Adaptive Context Engine) for efficient code reading.

### Rules
- Run `ace inspect <file>` instead of using the Read tool. It returns
  signatures by default, which is usually enough to understand a file.
- Start with `ace query <concept>` when you know the behavior you want
  but not the symbol name.
- Use `ace locate <path-fragment>` when you know or suspect the file path or basename.
- Run `ace embed` once per repo (it is incremental afterwards) so `ace query` can use embeddings.
- `ace query` is hybrid (lexical + embedding) once embeddings exist — use it for concept questions; use `ace search` for known identifiers. Add `--no-embed` for lexical-only results.
- Use `ace search <name>` when you already know the identifier.
- Use `ace refs <name>` to find candidate definitions, imports, exports, and usages by name.
- `ace refs a b c` checks several names in one call: one section per name, and a name whose only
  matches are definitions prints "No references".
- `ace refs Type::method` (or `Type.method`) narrows a common name to that type: definitions inside
  `Type`, calls written `Type::method`, and calls on `self`/`this` inside `Type`; other calls are counted.
  Results are syntactic name matches, not resolved binding identities. `--exact` is
  case-insensitive and matches a complete qualified name or its last segment.
- `ace refs` also lists member accesses (`obj.method()`, `p->draw()`, `Foo::bar()`) under "Member references" (JSON `members[]`, kind `"member"`).
  Every reference shows its source line and enclosing symbol, so callers usually need no further reads.
- Use `ace grep <text>` for exact strings, messages and comments; hits are listed under their enclosing definition (its line range and signature).
- Only escalate to `ace inspect <file> --level L2 --symbols name1,name2`
  or `ace inspect <file> --level L2 --symbol name1 --symbol name2`
  when you need to see implementation details of specific functions.
- Use the built-in Read tool only for non-code files (JSON, YAML, markdown, etc.)
```

**2. That's it.** No MCP config, daemon setup, or settings.json changes.
Claude Code will run `ace` via Bash just like it runs `grep` or `cat`.

**Optional: ace as MCP tools.** To offer ace as first-class tools instead of a
command behind Bash, register its MCP server (run in the project directory):

```bash
claude mcp add ace -- ace mcp
```

`ace mcp [--root path]` speaks newline-delimited JSON-RPC on stdio and resolves
the project root like any other command (nearest Git root, `--root`, or
`ACE_ROOT`). Any MCP client can launch it the same way.

## Supported languages

TypeScript, TSX, JavaScript, JSX, HTML, CSS, SCSS, PHP, Python, Bash, Rust, Go, Java, Kotlin, C#, C++, SQL, JSON, YAML.

SQL and YAML are currently supported for indexing and file inspection, but do not yet expose symbol extraction.

Any other file type is still indexed for its token count (visible in `ace ls`/`ace stats`), just without symbol extraction.

Adding more: install the tree-sitter grammar package and add its node
types to `src/parser.ts`.

## How it works

```
Agent runs: ace inspect src/auth/oauth.ts
                    │
          ┌─────────▼──────────┐
          │    Load SQLite cache│  (user cache/index.db)
          │    Check file mtime │
          │    Re-parse if stale│  (tree-sitter)
          └─────────┬──────────┘
                    │
          ┌─────────▼──────────┐
          │  Retrieval router   │
          │  Format at level L1 │  (signatures only)
          └─────────┬──────────┘
                    │
              stdout → agent
```

Tree-sitter parses source files into ASTs. ACE walks the AST to extract
symbols (functions, classes, methods, types, enums), builds compact
signatures by stripping body nodes, and estimates token costs. The index
is stored in SQLite for persistence across runs.

## Compared to reading files directly

A typical scenario: agent needs to understand the auth system, then edit
the refresh flow.

| Step | Raw file reads | With ACE |
|------|---------------|----------|
| Explore auth/ | 6 files → ~14,200 tokens | `ace ls` + `ace inspect` → ~800 tokens |
| Find refresh logic | (already loaded) | `ace search refresh` → ~100 tokens |
| Understand callers | 3 more files → ~6,800 tokens | `ace refs refresh` → ~150 tokens |
| Edit the method | (in context) | `ace inspect src/auth/oauth.ts --level L2 --symbol refresh` → ~200 tokens |
| **Total** | **~21,000 tokens** | **~1,250 tokens** |

## Notes

- Indexes are stored outside the source tree by default; no `.gitignore` entry is needed.
- Upgrading `ace` rebuilds the on-disk index cache automatically: a cache
  schema version bump triggers a one-time reindex the first time you run
  the new version, with no manual cache-clearing step required.
- The index only covers files with supported language extensions.
  Non-code files (configs, docs) still need the standard Read tool.
- Generated files are skipped: `*.min.*`, `*.bundle.*`, and JS/CSS whose
  first 64 KB looks minified (a 2,000+ character line and a 500+ character
  average). Signatures are capped at 1,000 characters for functions, methods,
  classes, and interfaces and 200 for values; `ace inspect` still shows the
  full text.
- Binary files are skipped even under a source extension (a NUL in the first
  8,000 characters, as Git judges it), such as MPEG transport streams saved
  as `.ts`.
- When no result matches a search by name, the text output starts with
  `No symbol named "<query>". Partial matches:` and JSON sets `nameMatched`
  to false.
- Upgrades that change symbol extraction reparse every file once (about 45 s
  on a 3,000-file repository). Embeddings reattach from the vector cache;
  only symbols whose text changed need `ace embed` again.
- Root precedence is: `--root`, then `ACE_ROOT`, then nearest Git root,
  then `cwd` if no Git repo is found.
- Plain text remains the default output for humans; add `--json` when an
  agent needs a stable machine-readable envelope.
- `--quiet` suppresses indexing logs on stderr.
- C/C++ macros that wrap declarations (`STDMETHODCALLTYPE`, `CALLBACK`,
  `CPP_11(: Int)`) can't be expanded by tree-sitter. `ace` blanks them before
  parsing, like ctags `-I`: macros the project itself defines as empty or
  identity (`#define X`, `#define X(a)`, `#define X(a) a`) are detected
  automatically; for macros from external SDK headers, list them in
  `.ace.json` at the project root:
  `{ "ignoreMacros": ["STDMETHODCALLTYPE", "CALLBACK", "DECLSPEC_NOTHROW()", "CPP_11(=)"] }`
  (`NAME` = expands to nothing, `NAME()` = whole call expands to nothing,
  `NAME(=)` = expands to its argument). Changing the list reindexes the project.
  Unknown ALL_CAPS macros in front of a name are also stripped from the
  extracted symbol name when they break the parse.
- Discovery honours `.gitignore` (nested files, negations), `.git/info/exclude`
  and your global ignore file (`core.excludesFile`, else
  `$XDG_CONFIG_HOME/git/ignore`) like ripgrep, inside a Git work tree, on top of
  the built-in skips (dot paths, `node_modules`, `dist`, `build`, `vendor`,
  `target`, `venv`, minified and bundled files). Set `ACE_NO_GITIGNORE=1`, or
  `{ "respectGitignore": false }` in `.ace.json`, to index ignored files too.
  Editing an ignore file takes effect on the next command. (Rust build only.)
- `ace query` defaults to a short top cluster (up to 5 results) to save context tokens.
- `ace query --max N` disables the automatic score-drop cutoff and returns up to `N` results.
- `ace query` supports `--kinds`, `--symbols-only`, `--files-only`, `--explain`,
  `--no-embed`, and `--embed-only`; see "Semantic search" above.
- `--exact` and `--from` are available on `locate`, `search`, `refs`, and `query`.
- `--in <path|glob>` (repeatable) on `search`, `refs`, and `grep` keeps only results under a
  directory or matching a glob (`crates/core`, `tests`, `*.rs`, `src/**/net`); `--from` only
  ranks nearer results first.
- `L3` is still available, but it is an escape hatch rather than the
  recommended agent workflow.
- Short aliases work: `ace i`, `ace f`, `ace s`, `ace r`, `ace l`, `ace q`.

## License

MIT

### Index location and cache management

Indexes live at `$XDG_CACHE_HOME/ace/indexes/<root-hash>/index.db` on macOS
and Linux (default `~/.cache/ace/indexes`), and at
`%LOCALAPPDATA%\ace\indexes\<root-hash>\index.db` on Windows.
The key is the first 16 hexadecimal characters of SHA-256 of the canonical
project root, so symlink aliases share an index. Moving a repository creates a
new key. `root.json` records its root, creation time, and last use; last use is
updated at most once per hour.

Set `ACE_INDEX_DIR` to override the base directory (`<ACE_INDEX_DIR>/<root-hash>/index.db`).
Otherwise, `"indexDir": "."` in the root's `.ace.json` keeps the index at
`<root>/.ace-index.db`. Other `indexDir` values are currently rejected.
An existing root index migrates automatically, preserving embeddings. If both
indexes exist, ACE uses the cached one and leaves the root index untouched.

Agent sandboxes that only allow writes inside the workspace (Codex
`workspace-write`, Claude Code's sandbox) block the cache, and every `ace`
command fails with `EACCES` or `operation not permitted` on a path under
`~/.cache/ace`. Add that directory to the sandbox's writable paths
(`sandbox.filesystem.allowWrite` in Claude Code, `writable_roots` under
`[sandbox_workspace_write]` in Codex), or keep the index in the repository
with `"indexDir": "."`. The `ace-code-navigation` skill tells agents to rerun
the command unsandboxed and then propose that settings change; the exact
snippets are in `skills/ace-code-navigation/references/sandbox-setup.md`.

```sh
ace cache list --json
ace cache prune --older-than 30d
ace cache clear --root /path/to/project
ace cache clear --all
```

`list` reports the root, index path, bytes including WAL, last use, and whether
the root exists. `prune` defaults to 30 days and also removes indexes whose
roots no longer exist. `clear` defaults to the current root. These commands
manage only indexes in the selected user cache; they never remove repo-local
indexes. `ace reindex` continues to reset the active index in place.
