# Changelog

## Unreleased

### Added

- `.svelte` files: the code in `<script>` (JS or TS), `<style>` (CSS or SCSS) and markup expressions is
  indexed at the component's own lines and columns; `{#snippet}` blocks are symbols, and component
  tags and directives are references. HTML pages now also index the code in their `<script>` and
  `<style>` blocks and `on*` event-handler attributes. A component is a symbol named after its
  file, Svelte 4 `$:` assignments are symbols, and `$store` reads are references to the store.
  Existing indexes re-extract once.
- `ace refs` prints a source line once when two records sit at the same position (a default
  import's local name and `default`).
- `ace grep <text>` (`--regex`, `--ignore-case`, `--max`): lines holding a text, listed under
  their enclosing definition (its line range and signature). `-C N`, `-A N`, `-B N` (or
  `--context`, `--after-context`, `--before-context`; at most 10) add context lines around each
  match, merged where windows overlap; `-i` is `--ignore-case`. The MCP `ace_grep` tool takes
  `context`.
- Usage errors for a flag a command does not take now print the command's synopsis, and name the
  ace equivalent of common grep/ripgrep flags (`-w`, `-E`, `--glob`, `-m`, ...).
- `ace mcp [--root path]` serves `search`, `refs`, `grep`, `inspect`, `query` and `locate` as MCP
  tools over stdio.
- The daemon (README, "Daemon"): a background service that keeps each repository's open index,
  the decoded vector matrix and the embedding models between commands. It is opt-in for now: turn
  it on with `ACE_DAEMON=1` or `"daemon": true` in `.ace.json`; `--no-daemon` and `ACE_NO_DAEMON=1`
  come first, then `ACE_DAEMON=0`, then `.ace.json`. With it on, every command goes to a running
  daemon and prints what it prints on its own, and `ace mcp` is a client of the same daemon (each
  tool call goes to it, progress lines arrive as progress notifications, an MCP cancellation acts
  as Ctrl-C does, and a running `ace_embed` or `ace_reindex` carries on in the daemon after
  `ace mcp` exits), so an MCP server and shell commands share one daemon, its indexes and its
  model.
- `ace daemon run` hosts the server core in the foreground behind a local socket (`AF_UNIX`, with
  loopback TCP and a token as the fall-back); `ace daemon status [--json]`, `stop [--now]`,
  `jobs [--all] [--json]` and `cancel <id>|--all` talk to it. `status` shows each daemon's build,
  settings, jobs and served counts, why the last one exited, the commands that ran without one
  (misses), failed starts and the next attempt, and what was blocked.
- Auto-start: on Linux and macOS a command that finds no daemon starts one (through a short-lived
  `ace daemon spawn`, in a session of its own, holding none of the command's pipes) and waits up
  to 500 ms for it (`ACE_DAEMON_START_WAIT_MS`). The daemon runs from a copy of the executable in
  `<cache>/ace/daemon-bin/<build>/` (in repo-local mode `.ace/daemon/bin/`), so `cp`,
  `cargo build` and `cargo install` over `ace` succeed and end it; its output goes to
  `daemon.log`. Failed starts, and daemons gone within their idle time without an exit record,
  back off the next start for 30 s, 2 min, 8 min, 32 min, then 1 h. Windows starts daemons the
  same way when `ace` is built with Rust 1.101 or newer (the trampoline is started with
  `inherit_handles(false)`, with no console, and the daemon in a hidden console and process group
  of its own, so a tree kill of the command spares it); built with an older Rust it starts none,
  and `ace daemon run` by hand works.
- A daemon that is not there, fails, or goes silent for 5 s (`ACE_DAEMON_SILENCE_MS`) makes the
  command (or MCP call) run on its own with the same output, and `status` counts the miss. A
  silent daemon during `embed` or `reindex` gets one reconnect, which joins the job. Settings:
  `ACE_DAEMON_IDLE_MS`, `ACE_DAEMON_GPU_IDLE_MS`, `ACE_DAEMON_REPO_IDLE_MS`, `ACE_DAEMON_CACHE_MB`,
  `"daemonCacheMb"`, `ACE_DAEMON_START_WAIT_MS`, `ACE_DAEMON_SILENCE_MS`, `ACE_DAEMON_DIR`;
  `ACE_DAEMON_TRACE=1` prints how each command or tool call was answered (`served`, or with the
  miss) and how long it took, and a standalone `ace mcp`'s exit report adds evictions,
  checkpoints and the memory allotted.
- The daemon closes a repository no command has used for 5 minutes (`ACE_DAEMON_REPO_IDLE_MS`):
  its index connections, matrix, watch and in-use mark. An idle daemon then holds no folder open
  (on Windows a parent folder of a watched repository can be renamed again); the next command
  opens the repository again and checks every file once. `status` and the trace report count
  these releases. A standalone `ace mcp` (daemon off) releases idle repositories the same way,
  from a timer thread that lives as long as the server. `ace --help` lists the knob, and the
  status file and `ace daemon status` show it among the start settings (an older daemon's status
  file reads as 5 minutes).
- The user's global git ignore file is found from the command's own `HOME`, `XDG_CONFIG_HOME`,
  `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM`. Its patterns are anchored at the project root.
- `ace cache list` sizes count the index, its WAL and its shared-memory file only.
- `--in <path|glob>` (repeatable) on `search`, `refs` and `grep` keeps only results under a path
  or matching a glob, and says how many matches it hid.
- `ace refs a b c` checks several names in one call, one section each.
- `ace refs Owner::name` keeps the definitions and references of `name` that belong to `Owner`.

### Upgrading: repo-local indexes move

- With `"indexDir": "."`, the index now lives at `<root>/.ace/ace.db`. The `.ace/` directory
  holds a `.gitignore` of `*`, so git ignores it with no edit to the repository's `.gitignore`
  (linked worktrees and non-git roots included). An existing `<root>/.ace.db` is moved there on
  first use with its embeddings; if it cannot be moved (an older `ace` has it open on Windows)
  it is used in place for that run. When both exist, `.ace/ace.db` wins, a line names the
  leftover, and `ace cache clear` removes it.

### Added: models with no sandbox setting

- In repo-local mode, models are found in `<root>/.ace/models/` before the user cache; a model
  read from the user cache is hard-linked there (never copied), and a download goes there when
  the user cache is not writable. A repository embedded once answers hybrid queries from a
  sandbox that cannot read the home directory. `ACE_MODEL_CACHE`, when set, is used alone.
- Operations a sandbox refuses (reading the model cache) print an `[ace] blocked:` line on every
  run, `--quiet` included, naming the path, the OS error, what ace did and what to do; repo-local
  roots also record it in `.ace/daemon/blocked`.

### Performance

- Windows: `ace` delay-loads the DLLs ONNX Runtime imports (DirectML, Direct3D 12, DXGI, SetupAPI,
  DbgHelp), so commands that don't embed start about 5 ms sooner (bare `ace` 15.1 to 10.3 ms).
  `dml` is used only when `DirectML.dll` is next to `ace.exe` or in `System32`.
- Root resolution asks `git rev-parse` only when a variable that changes Git's repository
  discovery is set (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR`, `GIT_CEILING_DIRECTORIES`,
  `GIT_DISCOVERY_ACROSS_FILESYSTEM`, `GIT_IMPLICIT_WORK_TREE`, `GIT_CONFIG_PARAMETERS`,
  `GIT_CONFIG_COUNT`), not for any `GIT_*` name. Shells that set `GIT_EDITOR` or `GIT_PAGER`, as
  agent harnesses do, no longer pay about 16 ms per command.
- `ace mcp` keeps what is expensive to start for its whole life: each repository's index
  connections (memory-mapped, with a larger page cache), the decoded vector matrix while the
  index's vectors are unchanged, the loaded embedding model, and resolved roots. Each lookup tool
  call runs as a job on its own thread, so a slow call no longer holds up the others; replies keep
  their request ids. On this repository a search call takes about 21 ms instead of 40 ms one-shot
  and a hybrid query about 25 ms instead of 167 ms (205 ms instead of 1 s on a 143k-symbol
  repository). Output is unchanged. Writes a lookup makes after an edit are ordered inside the
  process before the writer lock; with a progress token the call's wait lines arrive as progress
  notifications, `--quiet` or not. An MCP cancellation cancels the call's job.
- The daemon, measured on Windows 11 (Linux and macOS not yet): a hybrid `ace query` takes 43 ms
  instead of 169 ms through it on this repository and 226 ms instead of 1.0 s on CppCorpus;
  lookups are 2-30 ms faster from the CLI and 25-50 ms from `ace mcp` as its client; a search
  during another repository's bulk build takes 52 ms instead of 482 ms. No command was slower.
  A command that finds no daemon costs about 0.7 ms over a one-shot run.
- The kept memory is capped: `ACE_DAEMON_CACHE_MB` (default 1024) for matrices, caches and
  mappings, and `"daemonCacheMb"` in a repository's `.ace.json` for that repository's share. A
  repository opened when the total is spent closes idle repositories, least recently used first,
  and gets whatever is left when the others are busy (it is still served, with less kept). Kept
  connections have a 64 MiB WAL size limit, and when a repository's last call ends with the WAL
  over it (other readers kept it from being reset), that call runs a truncating checkpoint before
  it returns. A connection that ran a full index build is closed afterwards rather than kept,
  since the next build on it would load its rows about a quarter slower.
- The embedding models run in a child process (`ace daemon worker`, hidden), started when a call
  first needs a model and reached over its standard input and output, so GPU and model memory can
  be handed back by ending a process while the indexes stay open. The worker is closed after 3
  minutes without a model call while it holds a GPU session (`ACE_DAEMON_GPU_IDLE_MS`), otherwise
  after 10 (`ACE_DAEMON_IDLE_MS`), and started again on the next need. It exits with its parent,
  however that ends. A cancelled call ends only its own model call; a model call that does not
  stop 10 s after that ends the worker, not the server. When the worker dies during a call, the
  call is sent once more to a new worker; when that one dies too, the call fails with an internal
  error rather than answering a lexical result. A model that failed to load is not tried again for
  60 s. On DirectML a session that has already run gives slightly different vectors for a few
  inputs than a fresh one, so after its first model call a daemon or `ace mcp` can differ that
  slightly from a one-shot `ace embed` or `ace query`.
- On Windows, the daemon, `ace mcp` and the worker have no window, so Windows runs them under
  power throttling (EcoQoS) from a few seconds after they start, and CPU-bound work inside them
  (embedding, parsing) can run 30-45% slower than in a one-shot command. ace does not opt out
  yet; `powercfg /powerthrottling disable /path <ace.exe>` exempts the executable (README).

### Output

- `ace refs` shows each reference's source line, grouped by file, and collapses long runs of
  calls in one function. Once the exact name matched, partial-name matches are hidden; `--all`
  shows them. A name with only definitions says whether the word appears elsewhere as text.
- `ace search` and `ace locate` end with how many results `--max` left out.
- An `ace query` result found through its body shows the body line it matched (`matchLine`,
  `matchText` in JSON).
- `ace query`'s "run ace embed" notice is shown once per index.

### Waiting and long commands

- A command that waits for another process's writer lock says who holds it when the holder is
  this build or later (`[ace] another ace process (pid 4242, ace reindex) is updating this index;
  waiting for it to finish`), and repeats a `still waiting` line every 5 s. The holder names
  itself in `<index>-holder` beside the index (emptied on release; `ace cache clear` removes it
  with the other index files). `--quiet` silences both lines.
- `ace embed` prints `[ace] loading model <name>…` before loading a model (not for the fake
  embedder), and its `Embedding <done>/<total>…` line also moves between two writes, after each
  model call, instead of only once per 4,096 texts. A long discovery, stat sweep, batch-size
  trial or index build prints `[ace] still working: <stage>…` after 5 s without a line.
- `ace mcp` runs `embed` and `reindex` as the tools `ace_embed` and `ace_reindex`, with their
  progress lines as progress notifications. A repeat of the running command follows it to its
  result; another long command on the same repository, or any `force`, is refused with
  `[ace] error: ace embed is already running (job N)`. At most two full index builds run at once
  in the server; a third waits with `[ace] waiting for job N (ace reindex, 120/900 files)…`. A
  build that starts alone parses on three quarters of the cores, leaving the rest to lookups (on
  CppCorpus its rebuild is about 3% longer than on all of them, and a search meanwhile stays
  near its usual time instead of several times it), one that starts beside another on half.
  Cancelling the call cancels the job when no other call follows it. When stdin closes, lookups
  and embeds are cancelled and a rebuild is let finish; a job that does not stop 10 s after its
  cancel is left behind, and while one is, later calls run one-shot.
- Index runs and embeds can be cancelled by a host (the persistent `ace mcp`): a stopped
  rebuild keeps the previous index, a stopped incremental run keeps the chunks it committed, and
  a stopped embed keeps every written batch. A cancelled command exits with code 130
  (`cancelled`); one-shot commands are not affected.

### Deleting indexes

- `ace uninit [--root path] [--force]` removes the current root's index: its cache directory, or
  `<root>/.ace/` in repo-local mode.
- `ace mcp` marks each index it has open as in use (a shared lock on `<index>-open`; the host
  names itself in `<index>-host`). `ace cache clear`, `ace cache prune`, `ace uninit` and the
  recovery from a corrupt index then delete nothing and exit 1 with
  `index in use by the ace daemon (ace mcp, pid N): <path>; nothing was deleted. End that process
  first.` instead of failing part-way (on Windows, with os error 32). `ace mcp` has no tool for
  them; the server core runs them by closing the index first (`uninit` there refuses while an
  embed or reindex runs on the index, and `--force` cancels it), for the standalone daemon to
  come. Exit code 1 now also means "index in use" (JSON code `in_use`).

### Indexing and the store

- The daemon's watcher no longer vouches for a stale index in three cases: a `.gitignore` in a
  directory above the repository root or `.git/info/exclude` changed (including a `.git/info`
  folder created after the watch began, on Linux), and a file could not be read at the last
  refresh. Each makes the next refresh walk the tree; an unreadable file keeps it walking until a
  walk reads every file.
- A cold build or rebuild records its macro rules, dropped-file list and extractor versions in
  the same transaction as its rows, so a build that stops part way leaves nothing half-recorded.
- An index whose schema version cannot be read (a damaged or busy file) now fails to open with
  the read error instead of being treated as another schema and emptied.
- Indexes gain a vector generation (`vectorEpoch`, `vectorLinks`, `vectorContent` in `meta`,
  moved by triggers on the vector tables), so a long-lived reader can tell whether its decoded
  vectors are current. Existing indexes gain it on first open, keeping their vectors; an index
  that cannot be written then (another writer holds it) gets it on a later open.

### Parsing

- C-family files: an `#if`/`#else` group whose branches leave braces unbalanced keeps only its
  first branch, so later definitions are no longer lost.
- Kotlin: `open` used as a name and one-line `; private set` no longer stop extraction; a
  function's signature runs to its body.

## 3.0.0

ACE is now a native binary written in Rust. The Node/TypeScript implementation (2.x) is removed,
and with it `npm` installation. Commands, flags, the JSON envelope and exit codes 0 to 5 are the
same except as listed here.

### Upgrading

- Install with `cargo install --locked --path crates/ace-cli` (see the README).
- The index is a new file, `ace.db`, with its own layout. The first run reindexes, and
  `ace embed` has to be run again. Model files already in `~/.cache/ace/models` are reused.
- 2.x indexes (`index.db`, `.ace-index.db`) are not read or migrated. `ace cache clear` and
  `ace cache prune` remove a root's 2.x index along with the new one.

### Removed

- The background daemon: `ace daemon`, `ace serve`, `ACE_SOCKET`, `ACE_FRESHNESS`,
  `ACE_DAEMON_WATCH` and the other `ACE_DAEMON_*` variables. Every command runs in its own
  process. `--no-daemon` and `ACE_NO_DAEMON` are accepted and ignored.
- `--device webgpu` is accepted but always reports the runtime as unavailable.

### Command line

- `ace <command> --help` prints that command's help.
- A flag the command does not use, an extra positional argument, or a `--max` that is not a
  whole number (`--max 3x`, `--max=`) is a usage error (exit 2). 2.x ignored or misread these.
- `--kind a,b` is split on commas, like `--kinds`.
- The JSON envelope has a `schemaVersion` field.

### Output

- `ace inspect` at L0 and L1 starts every symbol entry with `L<line> `, so a follow-up read can
  go straight to the line.
- `ace search` and the `Definitions:` block of `ace refs` print one line per symbol,
  `file:line  [export ]signature`, instead of a kind-and-name line plus a signature line.
- When a symbol's name equals the `ace search` query, only those symbols and results scoring
  within 50 of the best are returned. `stats.trimmed` counts the rest and `--all` returns them.
- `cache list` orders equal entries by directory name.
- The `(N cached)` count on stderr is the number of files reused unchanged.

### Query

- Files whose symbol names contain the query are always candidates, so `ace query getUsers`
  finds `getUsers` even when other files match more words.
- A symbol or file matching only some of the query's words is kept with a reduced score
  instead of being dropped.
- The body of each symbol is in the full-text index, so a query can match words that appear
  only in code.
- A query made only of stopwords scores those words; a query with no letters or digits is
  `not_found`.
- `--kinds` filters file results as well as symbol results.
- The automatic score cutoff never splits results with equal scores.
- Non-ASCII letters are part of a word (`café` is one token).
- Nearest-vector search is an exact scan, so dense and hybrid results can differ from 2.x on
  repositories with more than about 800 embedded symbols. Real-model vectors differ slightly
  from 2.x.
- A stored embedding model the binary does not know is treated as unavailable (lexical results
  and a notice) instead of an internal error.

### Indexing

- Discovery honours `.gitignore` (nested files and negations), `.git/info/exclude` and the
  global ignore file. `ACE_NO_GITIGNORE=1` or `"respectGitignore": false` in `.ace.json` turns
  that off.
- One process at a time writes a root's index; a second one waits and says so on stderr.
- `ace reindex` builds once, and the delete and rebuild are one transaction, so an interrupted
  reindex leaves the previous index in place.
- A doc comment directly below a line of code is kept; 2.x required a blank line above it, so
  every documented member after the first lost its doc.
- More declarations are indexed:
  - Java: annotation type elements.
  - C#: fields, events, indexers, operators and destructors.
  - Rust: `impl Trait for Type` is named after the type, generic `impl` blocks are named, and
    trait function signatures and `macro_rules!` macros are symbols.
  - Go: grouped `var (...)` and `type (...)` declarations, `X, Y int`, and embedded fields.
  - PHP: enum cases.
  - Python: declarations in `elif` bodies, tuple and chained assignment targets, `type` aliases.
  - SCSS: `$variables`. CSS: rules inside `@layer` and `@container`.
- References are cleaner: no usage rows for parameter names, keyword-argument names, assignment
  targets or names without a letter or digit; PHP class names in `extends`, `implements`, type
  hints and `X::y()` are references; `use A\{B, C,}` no longer produces a bogus import.
- Text containing characters outside the Basic Multilingual Plane is parsed in one piece; 2.x
  could split a character at a 32,767-unit boundary.

### Cache management

- `cache clear --all` and `cache prune` remove only directories that hold an ace index, and
  refuse to run when the index directory is the current directory unless `ACE_INDEX_DIR` names it.
- `cache clear` on a root with a repo-local index (`"indexDir": "."`) removes nothing and prints
  how to delete it.
- An index whose `lastUsedAt` cannot be read counts as older than any cutoff and is pruned.
- A relative `XDG_CACHE_HOME` is ignored.
- Setting `ACE_INDEX_DIR` does not move an existing repo-local index.

### Embeddings

- Models run through ONNX Runtime. A binary built with `--no-default-features` has no embedding
  runtime and reports every model as unavailable.
- `ace embed` prints one stderr line per downloaded model file, and a download is written to a
  temporary name and renamed, so an interrupted download is never mistaken for a complete one.
- The default `--batch-size` is 16.
- `gpu` means DirectML on Windows and CoreML on macOS; CUDA needs the `embed-ort-cuda` feature.
