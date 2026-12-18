# Adaptive Context Engine (ACE)

ACE uses tree-sitter to index code for AI coding agents. Use `ace inspect`
to read a symbol list, signatures, selected definitions or a full file.

**Project status** — The daemon is opt-in.
See the [release roadmap](plans/roadmap.md) for verification and blockers,
the [changelog](CHANGELOG.md) for changes and the [backlog](TODO.md) for ideas.
The first command after upgrading rebuilds older indexes because extraction changed.

## CLI first, MCP optional

Every AI coding agent already knows how to run shell commands. No MCP config
or manually managed server is required. The agent just runs
`ace inspect src/auth.ts` via Bash and reads stdout. Works today with
Claude Code, Cursor, Codex — anything with a terminal.

For agents that take MCP servers, `ace mcp` serves the same lookups as MCP
tools (`ace_search`, `ace_refs`, `ace_grep`, `ace_inspect`, `ace_query`,
`ace_locate`), plus `ace_embed` and `ace_reindex`, over stdio; see
[Setup with Claude Code](#setup-with-claude-code). Each tool returns exactly
what the matching command prints.

The index is cached per user, so subsequent runs only
re-parse changed files. Cold start on a 5K-file project is ~2-3 seconds.
Warm cache hit is near-instant.

## Install

### Portable downloads

Download the archive and its matching `.sha256` from [GitHub Releases](https://github.com/amffz9/adaptive-context-engine/releases/latest).
No Rust toolchain is required. Extract the whole archive into a dedicated folder.
Run ACE directly or add that folder to your PATH. The binaries are unsigned.

**Windows x64** requires the [Microsoft Visual C++ x64 runtime](https://aka.ms/vs/17/release/vc_redist.x64.exe).
GPU acceleration uses the optional system DirectML library. From the download folder:

```powershell
$zip = 'ace-3.0.0-x86_64-pc-windows-msvc.zip'
if ((Get-FileHash $zip -Algorithm SHA256).Hash -ne ((Get-Content "$zip.sha256") -split ' ')[0]) { throw 'Checksum mismatch' }
Expand-Archive $zip -DestinationPath .
.\ace-3.0.0-x86_64-pc-windows-msvc\ace.exe --help
```

**Linux x64** targets Ubuntu 24.04 or a compatible distribution with glibc 2.39 and libstdc++.

```sh
sha256sum -c ace-3.0.0-x86_64-unknown-linux-gnu.tar.gz.sha256 &&
  tar -xzf ace-3.0.0-x86_64-unknown-linux-gnu.tar.gz &&
  ./ace-3.0.0-x86_64-unknown-linux-gnu/ace --help
```

For offline use, symbol search and `ace query --no-embed` work without a model.
For hybrid search, download or copy the model cache first.

### Optional Windows installer

From a source checkout, run `scripts/install.ps1 -Archive <path-to-zip>` with the checksum beside the archive.

**Use a dedicated ACE directory.** The installer accepts an empty directory or
an existing ACE package with matching executable metadata and no unrelated files.
Keep shared directories such as `.cargo\bin` separate. Use a trusted local archive
and checksum or a direct HTTPS source with `-From` and `-Version`. Redirects are disabled.

`install.ps1` verifies the checksum before extracting anything, installs into
`%LOCALAPPDATA%\Programs\ace\bin` (`-InstallDir` changes it; the directory is added to your user
`PATH` unless you pass `-NoPath`), runs `ace --help`, and restores the previous version if that
fails. A running daemon keeps the old build until you run `ace daemon stop`.

For macOS and ARM systems, build from source.

### Build from source

ACE is a single native binary, `ace`. Build it from source with the Rust toolchain from
[rustup](https://rustup.rs); the version pinned in `rust-toolchain.toml` is installed
automatically on the first `cargo` run.

```bash
git clone https://github.com/amffz9/adaptive-context-engine.git
cd adaptive-context-engine
cargo install --locked --path crates/ace-cli
```

That puts `ace` in `~/.cargo/bin`. To build without installing, run
`cargo build --release --locked -p ace-cli` and use `target/release/ace`; the file can be copied
to another machine with the same OS and CPU architecture.

### Build prerequisites

A C/C++ compiler is needed, because tree-sitter, SQLite and the tokenizer compile bundled C/C++
sources.

On Debian / Ubuntu, install every build prerequisite, including the ones that are often already
present:

```bash
sudo apt install build-essential pkg-config libssl-dev git curl ca-certificates
```

| Package | Why |
|---|---|
| `build-essential` | `gcc`, `g++`, `make` and libc headers for the bundled C/C++ sources |
| `pkg-config` | lets `openssl-sys` find OpenSSL |
| `libssl-dev` | OpenSSL headers: the ONNX Runtime build script pulls in `native-tls`, which uses OpenSSL on Linux |
| `git` | cloning the repository |
| `curl`, `ca-certificates` | installing rustup, and HTTPS downloads |

macOS needs the Xcode Command Line Tools (`xcode-select --install`). Windows needs the "Desktop
development with C++" workload from Visual Studio Build Tools. Neither needs OpenSSL, because they
use the system TLS libraries.

The build downloads a prebuilt ONNX Runtime, so it needs network access. Adding
`--no-default-features` skips ONNX Runtime and the download client (and with them the OpenSSL
requirement); that build has no embedding runtime, so `ace query` is lexical only.

### Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

[docs/code-standards.md](docs/code-standards.md) has the coding rules,
[docs/language-test-coverage.md](docs/language-test-coverage.md) describes what each language's
parser extracts, and [CHANGELOG.md](CHANGELOG.md) lists what changed from the 2.x (Node) releases.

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

# Several files in one call: each prints in the order given with the same flags,
# a file that fails prints its own error line, and the output stops at about
# 8,000 tokens with a closing line naming the files left out
ace inspect src/auth/oauth.ts src/auth/session.ts --level L0

# Paths from stdin with "-", one per line (search's "path:line" lines, grep's
# indented match lines and closing notes in parentheses are handled)
ace locate auth --quiet | ace inspect - --level L0
git diff --name-only | ace inspect -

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
# -C N (or -A / -B) adds up to 10 lines around each match, as "N- text"
ace grep "CREATE TABLE messages" -C 5
# Many hits: --count (-c) prints "<file>:<count>" per file, --compact the
# matching lines under their file without the enclosing definitions
ace grep "token expired" --count
ace grep "token expired" --compact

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

### Progress

Long work is never silent: a full index that takes more than 5 seconds (typically the first one
of a large repository) prints `[ace] indexing <root>: <done>/<total> files…` to stderr every
5 seconds, and `ace embed` prints `Embedding <done>/<total>…` every 2 seconds. `--quiet` silences
them; `ACE_PROGRESS_INTERVAL_MS` changes both intervals. The root in that line is the
auto-detected Git root, which may be a whole monorepo; pass `--root` to index only part of it.

By default every CLI command runs in its own process. Two commands that need to write the same
index take turns, and the one that waits says so on stderr. `ace mcp` keeps state between calls
(see [Setup with Claude Code](#setup-with-claude-code)), and so does the optional
[daemon](#daemon).

### Flag syntax

Value flags (`--max`, `--level`, `--root`, `--from`, `--kinds`, `--kind`,
`--symbols`, `--symbol`, `--model`, `--device`, `--dtype`, `--batch-size`,
`--write-batch-size`, `--sample-size`, `--older-than`) accept either `--flag value` or `--flag=value`.

Boolean flags (`--json`, `--quiet`, `--exact`, `--tree`, `--explain`,
`--symbols-only`, `--files-only`, `--no-embed`, `--embed-only`, `--force`,
`--profile`, `--all`) never consume the next argument as a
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
the vector cache in the index, so re-running it after edits only embeds
what changed. If fewer than half of the symbols are embedded, `ace query` stays
lexical and prints `ace: run "ace embed" to enable semantic results` on stderr
(`--quiet` silences it). `--exact` is always lexical.

### Models

Models run locally through ONNX Runtime (q8 quantized by default).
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
`webgpu`, `cuda`, `dml`, and `coreml`. `dml` (DirectML) is the Windows GPU backend and
`coreml` the macOS one. `cuda` needs a binary built with the `embed-ort-cuda` feature.
`webgpu` is accepted but always reports the runtime as unavailable, because this build of
ONNX Runtime has no WebGPU provider. `gpu` means DirectML on Windows, CoreML on macOS and
CUDA where it is compiled in; `auto` tries those and falls back to CPU.
DirectML needs `DirectML.dll` next to `ace.exe` or in `System32` (Windows 10 1903 and later);
without it `auto` uses the CPU and `dml` fails.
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

On DirectML, a model session that has already run gives slightly different vectors for a few
inputs than a fresh one. `ace mcp` keeps its sessions between calls, so after its first model call
its vectors can differ that slightly from a one-shot `ace embed` or `ace query`.

Precision precedence is `--dtype`, then `"embedDtype"` in `.ace.json`, then
`ACE_EMBED_DTYPE`, then `q8`. Supported values are `q8`, `fp16`, and `fp32`.
Precision is part of the vector-cache identity: switching dtype remaps every
symbol to vectors generated at that precision, while preserving the other
dtype's cache so switching back can reuse it safely.

Inference batch precedence is `--batch-size`, then `"embedBatchSize"` in
`.ace.json`, then `ACE_EMBED_BATCH_SIZE`, then `16`. On a 16-thread CPU, batch 16 embedded 2.6x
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
artifact repository, which supplies the quantized ONNX weights.

Model files are downloaded from the Hugging Face Hub on the first
`ace embed` (about 25 MB for arctic-xs; one stderr line per file) and cached in `~/.cache/ace/models`
(override with `ACE_MODEL_CACHE`). `ace query` never downloads: if the model
is not cached it falls back to lexical search with a stderr hint.

In repo-local mode (`"indexDir": "."`) models also live in the repository, so an
agent sandbox that blocks the home directory needs no setting: ace looks in
`<root>/.ace/models/` first, then the user cache. When it reads the user cache it
hard-links the files into `.ace/models/` (no extra disk; skipped when the volumes
differ), and when the user cache cannot be written a download goes into
`.ace/models/` instead. An explicit `ACE_MODEL_CACHE` is used alone. Anything a
sandbox refuses is printed on every run, `--quiet` included, as
`[ace] blocked: <operation> <path> (<error>). <what ace did>. <what to do>.` and
kept in `<root>/.ace/daemon/blocked`.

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

Offline / air-gapped use: copy a populated `ACE_MODEL_CACHE` directory from a machine that has
run `ace embed`. `ACE_HF_ENDPOINT` points downloads at a Hub mirror.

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
- Use `ace grep <text>` for exact strings, messages and comments; hits are listed under their enclosing definition (its line range and signature). `-C N` (`-A`/`-B`) adds context lines around each hit, the cheaper read when the enclosing body is large or there is none. `--count` prints only the matches per file and `--compact` drops the definitions, for texts with many hits.
- Inspect several files in one call (`ace inspect a.ts b.ts`), or pipe paths in with `-`
  (`ace locate auth --quiet | ace inspect - --level L0`).
- Only escalate to `ace inspect <file> --level L2 --symbols name1,name2`
  or `ace inspect <file> --level L2 --symbol name1 --symbol name2`
  when you need to see implementation details of specific functions.
- Use the built-in Read tool only for non-code files (JSON, YAML, markdown, etc.)
```

**2. That's it.** No MCP config or settings.json changes.
Claude Code will run `ace` via Bash just like it runs `grep` or `cat`.

**Optional: ace as MCP tools.** To offer ace as first-class tools instead of a
command behind Bash, register its MCP server (run in the project directory):

```bash
claude mcp add ace -- ace mcp
```

`ace mcp [--root path]` speaks newline-delimited JSON-RPC on stdio and resolves
the project root like any other command (nearest Git root, `--root`, or
`ACE_ROOT`). Any MCP client can launch it the same way. `ace_inspect` takes `files` (more
paths after `file`, as `ace inspect a b c` does) and `ace_grep` takes `count` and `compact`.

The server serves each call as a job on its own thread and the answers equal what the CLI
prints. Edits are picked up at once, and other `ace` processes keep working on the same index.
With [the daemon](#daemon) switched on it is a client of that daemon, so it and `ace` in a shell
share one set of open indexes and one model; otherwise it keeps them itself for its own life, and
`ACE_NO_DAEMON=1` makes it run each call afresh.

`ace_embed` and `ace_reindex` run in the server too. With a progress token their progress lines
arrive as progress notifications, and cancelling the call cancels the embed, which keeps every
batch it wrote, so the next embed resumes.

## Daemon

The daemon is a background service that keeps what is expensive to start: each repository's open
index (memory-mapped), the decoded embedding matrix, and the embedding models, which live in a
child process of its own (`ace daemon worker`, hidden). It is **off by default** while it is
checked on Linux and macOS; turn it on with `ACE_DAEMON=1` (or `"daemon": true` in `.ace.json`).
Commands then go to it and print exactly what they print on their own. Measured on Windows 11
(medians): a hybrid `ace query` takes 43 ms instead of 169 ms on this repository and 226 ms
instead of 1.0 s on CppCorpus; a lookup 2-30 ms less; a search during another repository's
bulk build 52 ms instead of 482 ms. No command was slower through it.

**Switch.** The first setting that applies decides: `--no-daemon` (this call), `ACE_NO_DAEMON=1`,
`ACE_DAEMON=0|1`, then `"daemon": false|true` in `.ace.json`. "Off" means a command neither
connects to a daemon nor starts one; it does not stop a running one.

**One daemon.** With it on, `ace mcp` is a client too: each tool call goes to the same daemon as
the shell's commands, so the MCP server and `ace` in a shell share one daemon, its indexes and
its model. An MCP cancellation acts as Ctrl-C does, and a running `ace_embed` or `ace_reindex`
carries on in the daemon after `ace mcp` exits. Configuring the MCP server also helps agents that
run `ace` in a sandbox: the host starts `ace mcp` outside the sandbox, so the daemon it starts
has full access (the home directory, the models, the network), and a sandboxed `ace` in a Bash
call only has to connect to it.

**Start.** On Linux and macOS a command that finds no daemon starts one and waits up to 500 ms
for it (`ACE_DAEMON_START_WAIT_MS`). On Windows this works when `ace` is built with Rust 1.101 or
newer; built with an older Rust nothing starts a daemon by itself, so run `ace daemon run` in a
terminal (it runs in the foreground behind a local socket, `AF_UNIX` or loopback TCP with a
token). The daemon runs from a copy of `ace` in `~/.cache/ace/daemon-bin/` (`.ace/daemon/bin/` in
repo-local mode), so rebuilding or replacing `ace` never touches it, and it ends within seconds
of that. Its socket, lock, status and `daemon.log` live in `~/.cache/ace/daemon/`
(`ACE_DAEMON_DIR`), or `<root>/.ace/daemon/` in repo-local mode. When starts keep failing, or
daemons keep dying with the command that started them (a sandbox), commands stop starting them
for 30 s, then 2, 8 and 32 minutes, then hourly.

**Commands.** `ace daemon status [--json]` shows each daemon's build, settings, jobs, what it
served, why the last one exited, the commands that ran without one (misses), failed starts and
the next attempt, and what was blocked. `ace daemon stop [--now]` stops it (a bulk embed or
reindex is finished first unless `--now`), `ace daemon jobs [--all]` lists its jobs, and
`ace daemon cancel <id>|--all` cancels them.

**Fall-back.** When no daemon answers, or it fails or goes silent for 5 seconds
(`ACE_DAEMON_SILENCE_MS`), the command runs on its own with the same output, and `status`
counts the miss. When the daemon goes silent during `embed` or `reindex`, the client reconnects
once to join the job. Ctrl-C in the only client of a job cancels it; in a client that joined, it
leaves the job running.

**Jobs.** An `ace embed` while the same embed runs follows that run to its result; a different
long command on the same repository (`reindex`, or `embed --force`) is refused with the running
job's id. At most two full index builds run at once; a third waits and says for which job. A
build that starts alone parses on three quarters of the cores (the rest keeps lookups quick), one
that starts beside another on half.

**Watcher.** For a repository with at least 1,000 files the daemon watches the tree, so a command
looks only at the files that changed instead of checking every file. It never answers from a
stale view: each command waits (up to 50 ms) for a marker file's own event, and when it cannot
vouch for the change list (no marker, a directory or ignore file changed, events dropped, 5
minutes since the last full check) it checks every file as before. The marker lives in
`<root>/.git/ace-watch/` on Windows and in the index directory on Linux; macOS has none yet, so
there every command checks every file. On CppCorpus (4,500 files) a `search` through the
daemon takes 70 ms instead of 137 ms without the watcher on Windows, 40 instead of 56 on Linux.
`ACE_DAEMON_WATCH=0` turns the watcher off.

**In use.** While a daemon (or `ace mcp`) has an index open it marks it in use. `ace cache clear`,
`ace cache prune` and `ace uninit` run one-shot meanwhile delete nothing and say so: `index in
use by the ace daemon (ace mcp, pid N): <path>; nothing was deleted. End that process first.`
`ace uninit` run through the daemon closes the index first (`--force` cancels a running embed or
reindex instead of refusing).

**Settings.** Daemons take start-time settings from the client that started them and show them in
`status`; a later client with other values does not change a running one.

| Setting | Default | Meaning |
|---|---|---|
| `ACE_DAEMON_IDLE_MS` | 600000 | Idle time before the daemon exits, and before the model worker is closed. |
| `ACE_DAEMON_GPU_IDLE_MS` | 180000 | The same, while a GPU session is loaded (hands the GPU memory back while the indexes stay open). |
| `ACE_DAEMON_CACHE_MB` | 1024 | Total memory kept for matrices, caches and mappings. |
| `ACE_DAEMON_REPO_IDLE_MS` | 300000 | Idle time before the daemon closes a repository (its index, matrix and watch). |
| `ACE_DAEMON_WATCH` | on | `0` turns the watcher off (every command checks every file). |
| `"daemonCacheMb"` in `.ace.json` | none | Cap for that repository. |
| `ACE_DAEMON_START_WAIT_MS` | 500 | Wait for a daemon a command just started. |
| `ACE_DAEMON_SILENCE_MS` | 5000 | Longest gap between frames before the daemon counts as silent. |
| `ACE_DAEMON_DIR` | `~/.cache/ace/daemon` | Daemon directory. |
| `ACE_DAEMON_TRACE=1` | off | One stderr line per command or tool call: who answered and how long it took. |

The memory goes first to the embedding matrix, then to page caches, then to mapping the index
file; a repository that does not fit gets less (it is still served), and idle repositories are
closed, least recently used first, to make room for another. A repository no command has used for
5 minutes is closed as well (`ACE_DAEMON_REPO_IDLE_MS`); the next command opens it again and
checks every file once; a standalone `ace mcp` does the same. Connections keep the write-ahead log to 64 MiB. A model crash, or a model call that will not stop, costs the worker, not the daemon.

**Windows.** Leave the default power policy in place. The latest
[measurements](plans/roadmap.md#1-stabilize-the-daemon) showed little change in rebuild
times with throttling disabled. The embedding comparison had only two samples under load.
On DirectML a
session that has already run gives slightly different vectors for a few inputs than a fresh one,
so after its first model call the daemon can differ that slightly from a one-shot `ace embed` or
`ace query`. A daemon started by hand from `target\release\ace.exe` keeps Windows from replacing
that file; the daemons commands start run from a copy. While a daemon watches a repository, a
**parent** folder of it cannot be renamed ("Access is denied"; renaming or deleting the repository
itself works); the daemon releases it 5 minutes after the last command on that repository
(`ACE_DAEMON_REPO_IDLE_MS`), and `ace daemon stop` at once.

**Rollout.** Windows builds compiled with Rust 1.100 require manual daemon startup.
Auto-start tests passed on 1.101.0-beta.7. Stable Windows auto-start, native Linux
and macOS checks remain open.

## Supported languages

TypeScript, TSX, JavaScript, JSX, HTML, Svelte, CSS, SCSS, PHP, Python, Bash, Rust, Go, Java, Kotlin, C#, C, C++, SQL, JSON, YAML.

ACE treats `.c` as C and `.C` and `.h` as C++ on all platforms.
See [language coverage](docs/language-test-coverage.md) for parser limitations.

SQL and YAML are currently supported for indexing and file inspection, but do not yet expose symbol extraction.

Any other file type is still indexed for its token count (visible in `ace ls`/`ace stats`), just without symbol extraction.

Adding more: add the tree-sitter grammar crate and its node types in
`crates/ace-lang`.

## How it works

```
Agent runs: ace inspect src/auth/oauth.ts
                    │
          ┌─────────▼──────────┐
          │    Load SQLite cache│  (user cache/ace.db)  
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
  Editing an ignore file takes effect on the next command.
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

## Set up Codex or Claude Code

Run `ace setup` to preview changes for detected agents. No index, daemon or model is
needed. Choose an agent explicitly to install the bundled navigation skill and
allow its sandbox to write to the shared ACE cache across repositories.

```sh
ace setup
ace setup --agent codex --apply
ace setup --agent claude --project --apply
ace setup --check
ace setup --agent claude --project --rollback
```

| Agent | User settings | Skill directory | Optional project file |
| --- | --- | --- | --- |
| Codex | `~/.codex/config.toml` | `~/.agents/skills/ace-code-navigation` | `AGENTS.md` |
| Claude Code | `~/.claude/settings.json` | `~/.claude/skills/ace-code-navigation` | `CLAUDE.md` |

ACE respects `CODEX_HOME` and `CLAUDE_CONFIG_DIR` for settings. An existing Codex
skill under `$CODEX_HOME/skills` is updated in place. Review the listed files
before applying. Setup replaces bundled skill files, merges the cache path into
the existing write list and leaves the sandbox mode unchanged. It may reformat
Claude JSON. With `--project`, it also appends a marked note in the current directory.

`--check` reads the files and exits 1 if changes are pending or no agent is
detected. It cannot verify permissions in a running session. Restart the agent
after changing settings. For a custom `ACE_INDEX_DIR`, verify that the preview
points to a dedicated directory before granting write access.

Each agent keeps **one backup** in `ace-setup-backup.json` beside its settings.
Keep it private because it contains the full contents of changed files.
An unchanged apply preserves the backup. Roll back with the same agent and,
for project changes, the same directory and `--project`. Rollback stops if a
file has since been edited. Created directories and the lock file can remain.

## Index location and cache management

Indexes default to `~/.cache/ace/indexes/<root-hash>/ace.db` on all platforms,
including Windows. An absolute `XDG_CACHE_HOME` replaces `~/.cache`.
The key is the first 16 hexadecimal characters of SHA-256 of the canonical
project root, so symlink aliases share an index. Moving a repository creates a
new key. `root.json` records its root, creation time, and last use; last use is
updated at most once per hour.

Set `ACE_INDEX_DIR` to override the base directory (`<ACE_INDEX_DIR>/<root-hash>/ace.db`).
Otherwise, `"indexDir": "."` in the root's `.ace.json` keeps the index at
`<root>/.ace/ace.db`. The `.ace/` directory holds a `.gitignore` of `*`, so git
ignores it with no edit to your own `.gitignore`, in linked worktrees too. An
index an earlier version kept at `<root>/.ace.db` is moved into `.ace/` on first
use, embeddings included. Other `indexDir` values are rejected. A relative
`XDG_CACHE_HOME` is ignored, as the XDG specification requires.

Agent sandboxes that only allow writes inside the workspace (Codex
`workspace-write`, Claude Code's sandbox) block the cache, and every `ace`
command fails with a permission or "unable to open database file" error on a path under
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
manage only indexes in the selected user cache; they never remove a repo-local
index, and `clear` says so when the current root has one (it does remove a
`<root>/.ace.db` an earlier version left beside `.ace/ace.db`). `clear --all` and `prune` remove
only directories that hold an ace index. `ace reindex` resets the active index in place.

```sh
ace uninit [--root /path/to/project] [--force]
```

`uninit` removes the current root's index: its cache directory, or
`<root>/.ace/` in repo-local mode, after which the repository can be deleted.
While `ace mcp` has an index open, `cache clear`, `cache prune` and `uninit`
run from a shell delete nothing and name the server and its pid (exit 1); end
that process (or the MCP session that started it) first; `ace mcp` offers no
tool for them. After the server exits the index files are free again, on
Windows too.

## License

MIT

## License and public history

ACE is available under the [MIT license](LICENSE). See [third-party notices](THIRD-PARTY-NOTICES.md) for bundled components.

This repository preserves the development history with personal identifiers and private benchmark data removed. Historical measurements refer to the original benchmark runs. The search ranking tests use synthetic symbols and independent SQLite results.
