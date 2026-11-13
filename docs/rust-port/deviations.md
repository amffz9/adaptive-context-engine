# Deviations register (Rust port)

A deviation is a deliberate, recorded difference between the Rust build and the oracle (the Node
build pinned in `plans/rust-port/oracle.txt`). Policy: `plans/rust-port/00-overview.md`, "Policy:
correct behaviour over faithful copies". Design of the defect-fix pass:
`plans/rust-port/defect-fixes-design.md` (item numbers below are its section 1 numbers).

This file is temporary in its present form: at cutover (milestone 5) the compatibility switch,
Stage A of the parity harness and the oracle `expected` fields of the goldens are deleted, and the
register keeps only the behaviour, reason and test columns.

## How a deviation stays provable

- Every defect-fix deviation is one variant of `ace_core::deviation::Deviation`
  (`crates/ace-core/src/deviation.rs`). The list is closed; packets add branch and fire points,
  never variants (milestone 3's wiring packet M3-0 added the two embeddings ids `E-D1` and
  `E-download`). `cargo test -p ace-core` fails if a variant has no row in the second table.
- `ACE_COMPAT` (hidden, removed at cutover): unset = every deviation active (shipped behaviour);
  `all` = oracle behaviour; a comma list turns just those off. Entries: an id (`Q1`, `X3-doc`), an
  id group (`X1` = every `X1-*`), `extraction` (every `X*`) or `commands` (every other id). Case is
  ignored; an unknown entry is ignored with a warning on stderr.
- `ACE_DEVIATION_TRACE=<file>`: at exit the CLI appends one JSON line per fired deviation and
  path, `{"deviation":"X3-doc","path":"src/a.ts"}`; `path` is the file being extracted, or `-` for
  a command-time fire.
- Extractor versions in the index `meta` are `<base>` when every extraction deviation is active
  and `<base>+compat:<hex mask of the inactive extraction bits>` otherwise, so an index built in
  one mode is re-extracted in the other.
- Parity (`cargo xtask parity`): Stage A runs the Rust build with `ACE_COMPAT=all` and must show
  zero differences from the oracle; Stage B1 (extraction, every deviation active) and B2 (commands,
  `ACE_COMPAT=extraction`) must show zero differences that no trace fire explains; Stage C reports
  the combined effect per row and per deviation.
- Goldens: `tests/golden/parse/*.json` and the inline goldens keep the oracle's output and run
  under `ACE_COMPAT=all`. `tests/golden/overlay/<golden-stem>.<id>.json` (`{deviations, expected}`)
  re-runs one golden with only the listed deviations active; `tests/golden/fixed/<id>-<name>.json`
  (`{path, source, macroRules, deviations, expected}`) is a new hand-written golden run the same
  way. Overlay and fixed `expected` values are reviewed by hand, never generated unreviewed.
- Engine and CLI tests that replay recorded oracle runs run under compat (`deviation::scoped(ALL)`
  in process, `ACE_COMPAT=all` for the binary); fixed-mode tests sit next to them.

## Register format

Each row: id (the `Deviation::id()` text, in backticks), design items, packet, behaviour (oracle
-> Rust), reason, test (file and test name, or golden path), harness handling, status.

Status values, updated by the packet that changes them (one column, no other edits):

- `planned`: registered, no branch point yet (the build behaves as the oracle).
- `landed <packet>`: branch and fire points in place, tests added; Stage A still zero.
- `verified`: PZ gate passed (Stage A zero, B1/B2 zero unattributed, C reviewed).
- `implemented`: written by PZ for every row of table 2: branch and fire points and tests in
  place and the PZ gate passed (the report is `plans/rust-port/defect-pass-report.md`). A
  qualifier after it names what is narrower than the design.
- `shipped`: in place before the defect-fix pass (no switch; handled as described).

## 1. Shipped deviations (no compatibility switch)

| Deviation | Why | Test | Harness handling | Status |
|---|---|---|---|---|
| Nearest-vector search is an exact scan, not a sign-bit shortlist followed by a rerank; results differ above 800 embedded symbols | Simpler, and returns the true nearest vectors | milestone 3 (`contracts/embeddings.md`) | embed/hybrid parity only on roots within the shortlist size | planned (milestone 3) |
| Paths sort in code-point order everywhere, not ICU locale order (made in the oracle first, commit `840a4cb`) | `refs` and `ls` order by path alone and `search` truncates after sorting | parity on every corpus | none needed (oracle changed) | shipped |
| Index file is `ace.db` with its own layout (`ace-rs-2`); the first Rust run reindexes and re-embeds | Coexistence, faster writes | `crates/ace-store/tests/store.rs` | dumps compared, not files | shipped |
| Either build's `cache clear` or `prune` removes both builds' indexes for a root | Shared directory | `crates/ace-engine/tests/maintenance.rs` | maintenance differential run | shipped |
| Legacy `.ace-index.db` move is not ported; `ACE_INDEX_DIR` does not move a repo-local index (item 24) | Node-era format | `crates/ace-engine/tests/maintenance.rs` (`ace_index_dir_in_a_repo_local_root_leaves_the_local_index_untouched`) | maintenance differential run, explained | shipped |
| `ace <command> --help` works; a flag a command does not use, or an extra positional, is a usage error | Clearer errors | `crates/ace-cli/tests/cli.rs` | parse-error rows not in workloads | shipped |
| A non-numeric `--max` is a usage error | Clearer errors | see `A50` below | see `A50` | implemented (`A50`) |
| Envelope gains `schemaVersion` | Lets consumers detect future changes | `crates/ace-cli/tests/cli.rs` | masked key | shipped |
| Content hash algorithm changes | Internal only | `crates/ace-engine/tests/indexer.rs` | `fileHash` masked | shipped |
| `ace daemon` and `ace serve` are absent until milestone 4 decides; `--no-daemon` and `ACE_NO_DAEMON` are accepted and ignored | Owner's decision | `crates/ace-cli/tests/cli.rs` | not compared | shipped |
| `cache clear --all` / `prune` / `clear` refuse with a usage error when the index directory is the cwd and `ACE_INDEX_DIR` does not name it (first half of item 17) | Never delete a directory not identified as an ace cache | `crates/ace-engine/tests/maintenance.rs` | maintenance differential run, explained | shipped |
| `reindex` builds once, not twice (item 19); stderr shows one pass's progress lines | The second build did nothing | `crates/ace-engine/tests/maintenance.rs` | `index.*` rows excluded; differential run explained | shipped |
| Delete and rebuild in `reindex` are one transaction (item 20) | A crash leaves the previous index | `crates/ace-engine/tests/indexer.rs` | not observable to the oracle | shipped |
| One writer per root: a write lock, wait on stderr (item 21) | Two processes never index one root at once | `crates/ace-engine/tests/indexer.rs` | not observable to the oracle | shipped |
| `cache list` orders equal entries by directory name, not `readdir` order (item 34) | Stable output | `crates/ace-engine/tests/maintenance.rs` | maintenance differential run | shipped |
| Help names `ace.db`, without the migration sentence (item 35) | Matches the Rust index | `crates/ace-cli/src/help.rs` tests | help not compared | shipped |
| `cache` `indexPath` is the Rust file `ace.db` | Matches the Rust index | `crates/ace-engine/tests/maintenance.rs` | `index.db` -> `ace.db` mask in the differential run | shipped |
| HOME-unset fallback reads `/etc/passwd` only | No libc account lookup | `crates/ace-engine/tests/discovery_location.rs` | not compared | shipped |
| Vector tables are the `ace-rs-3` layout: `vector_cache(id, model, dim, textHash, vec)` keyed by `(model, dim, textHash)` with an xxh3-128 text hash, `symbol_vectors(symbolId, vectorId)`, no sign bits (embeddings deviation 2) | Internal; the first `ace-rs-3` run reindexes | milestone 3 (`contracts/embeddings.md` sections 4.1, 11) | not observable (counts, `stats.vectors` and query output equal) | planned (milestone 3) |
| Real-model vectors differ from Node's; hybrid and dense output with a real model is judged by `bench/retrieval_eval.py`, not parity (embeddings deviation 3) | Owner decision (runtime bake-off) | milestone 3 (`contracts/embeddings.md` section 15) | parity runs only under `ACE_EMBEDDER=fake` | planned (milestone 3) |
| The `detail` part of `embed_model_unavailable` is the Rust loader's (`model file not found: <path>`), not transformers.js's (embeddings deviation 4) | Names the cache path actually checked | milestone 3 (`crates/ace-cli/tests/embed_golden.rs`, R rows) | R-row detail masked in the golden replay | planned (milestone 3) |
| `embed` takes the root's writer lock per write transaction, never across a model call (embeddings deviation 5) | One writer per root, as for indexing | milestone 3 (`contracts/embeddings.md` section 6.5) | not observable to the oracle | planned (milestone 3) |
| A build without a runtime feature reports every registry model as unavailable (`this build has no embedding runtime`) (embeddings deviation 6) | Runtime chosen by Cargo feature | milestone 3 (`contracts/embeddings.md` section 3.1) | parity runs only under `ACE_EMBEDDER=fake` | planned (milestone 3) |
| Downloads write `<file>.part-<pid>` and rename it over the final name; transformers.js writes in place (embeddings deviation 7) | An interrupted download never looks complete | milestone 3 (`contracts/embeddings.md` section 3.5) | not compared | planned (milestone 3) |
| `embed` batches and writes like oracle commit `ebfa18c`, not the contract's 32-group loop: `--write-batch-size` defaults to 4096 (the contract said 32), `--batch-size` to 1, and uncached texts are embedded shortest first. The recorded golden runs (E01 `Embedding 32/39...`) replay with `ACE_EMBED_WRITE_BATCH_SIZE=32` | The CLI follows the TS it ports; the library entry `embed_project` keeps the 32-group behaviour for the milestone-3 tests | `crates/ace-engine/tests/embed.rs`, `crates/ace-cli/tests/embed_golden.rs` | golden replay sets the env var | shipped |
| New fields and text: `embed` data gains `device`, `dtype`, `batchSize`, `writeBatchSize`, `batchTrials`, `profile`, `timings`; `stats.vectors` gains `dtype`; the embed summary reads `[q8, dim D, device cpu, batch B]` and `Vectors:` reads `(model, dtype, dim D)`; `embed` and `query` accept `--device`; the `embed` usage text lists the new flags; `ace benchmark` exists. All as in the TS at `ebfa18c`, so they differ from the pinned oracle's recordings | The oracle recordings predate the GPU options | `crates/ace-cli/tests/embed_cli.rs`, `crates/ace-cli/src/render.rs` tests | golden replay rewrites them back to the recorded shape | shipped |
| Vector cache key carries the precision: q8 keeps the plain model name, other precisions use `model#dtype=fp16`; the index records `embedDtype` in `meta` (absent means q8). No schema bump | A q8 index from the same Rust build stays valid | `crates/ace-store/tests`, `crates/ace-engine/tests/embed.rs` | not observable | shipped |
| `--device webgpu` is accepted and reports the runtime as unavailable; the ONNX Runtime build has no WebGPU provider. `gpu` maps to DirectML on Windows, CoreML on macOS, CUDA only with the `embed-ort-cuda` feature; `auto` falls back to CPU | Provider set follows the OS; a default build needs no GPU SDK | `crates/ace-embed/src/runtime_ort.rs`, `crates/ace-embed/tests/real_embed.rs` (opt-in) | not compared | shipped |
| Windows has no daemon; `ace daemon` and `ace serve` are absent in the Rust build on every OS (see above), so nothing falls back to in-process only on Windows | Windows daemon parity is out of scope | `crates/ace-cli/tests/cli.rs` | not compared | shipped |
| `E-download`: `embed` prints one stderr line per downloaded model file (the oracle's transformers.js showed progress bars) | Visible first-run download | `crates/ace-embed/src/download.rs` tests | not compared | shipped |
| Queued for after parity, each its own deviation when built (item 54): `.gitignore`, `.c` files, upper-case extensions on Linux, HTML script and style blocks, import records for Rust, C#, Bash and SCSS, C# and TypeScript interface members, re-extracting only C-family files when macro rules change | Features, approved in principle | - | each takes the Stage A/B handling | planned (own packets) |

Oracle drift, not deviations: oracle commit `ebfa18c` already indexes every file (`discoverSourceFiles(root, null)`), keeps files no language extracts from as raw rows (`files.parsed = 0`, token count only), skips binaries, shows `(~T tokens, no symbols)` in `ls`, counts only parsed files under `Languages:` in `stats` and adds `parsedFiles`, `rawFiles`, `rawFileTokens` plus the `Other files (no symbols)` line. The Rust build now matches it (`files.parsed` is added to an existing `ace-rs-3` index in place; no vectors are dropped). Output equals the oracle's, so there is no switch.

## 2. Defect-fix pass deviations (compatibility switch)

Harness handling for every row: Stage A runs with the deviation off (zero differences required);
"B1" = differences in the index dump must be explained by an index-time fire for that file;
"B2" = differences in a command row must be explained by a fire during that row; C reports.

| Id | Items | Packet | Behaviour (oracle -> Rust) | Reason | Test | Harness | Status |
|---|---|---|---|---|---|---|---|
| `Q1` | 1 | PQ | `query getUsers` misses `getUsers` when other seeds exist -> files whose symbol names contain the query are added as seeds | Seeds replaced instead of added | `plans/rust-port/contracts/examples/query/fixed-q1.json` | B2 | implemented |
| `Q2` | 2, 3 | PQ | stopword-only queries return arbitrary results, `!!!` returns results, matched > total -> raw tokens score, token-less lexical query is `not_found` (in hybrid mode only the dense hits are returned, without the arbitrary lexical candidates the oracle fuses in; dense mode already returns dense hits only) | Arbitrary output | `crates/ace-cli/tests/query.rs`, `crates/ace-cli/tests/embed_golden.rs` | B2 | implemented |
| `Q5` | 5 | PQ | `--kinds` does not filter file results -> it does | Flag ignored for files | `crates/ace-engine/tests/query.rs` | B2 | implemented |
| `Q7` | 7 | PQ | score cutoff splits tied scores -> ties are kept together | Order-dependent truncation | `crates/ace-engine/tests/query.rs` | B2 | implemented |
| `Q14` | 14 | PQ | non-ASCII letters split tokens (`café` -> `caf`) -> Unicode letters are token characters | Wrong matches for non-ASCII names | `crates/ace-engine/tests/query.rs` | B2 | implemented |
| `A16` | 16 | PA | `--kind a,b` is one invalid kind -> split like `--kinds` | Inconsistent flags | `crates/ace-cli/tests/cli.rs` | B2 | implemented |
| `A50` | 8, 9, 50 | PA | `--max 3x` is 3, `--max=` disables the cutoff -> both are usage errors (`Invalid --max value: <raw>`, exit 2) | Registered deviation never implemented; silent misparse | `crates/ace-cli/tests/cli.rs` | B2 | implemented |
| `M17` | 17 | PM | `clear --all` removes any 16-hex directory -> only directories holding `root.json`, `ace.db` or `index.db` | Never delete an unidentified directory | `crates/ace-engine/tests/maintenance.rs` | maintenance differential run | implemented |
| `M23` | 23 | PM | repo-local `cache clear` silently removes nothing -> warning `Repo-local index <root>/.ace.db is not managed by ace cache; delete it to rebuild.`, nothing deleted (owner A2) | Silent no-op | `crates/ace-engine/tests/maintenance.rs` | maintenance differential run | implemented (text output prints the warning as a second line, `crates/ace-cli/src/render.rs` `cache_text_appends_envelope_warnings`) |
| `M25` | 25 | PM | relative `XDG_CACHE_HOME` used -> ignored (`$HOME/.cache`) | XDG Base Directory spec | `crates/ace-engine/tests/discovery_location.rs` | maintenance differential run | implemented |
| `M28` | 28 | PM | unparseable `lastUsedAt` never pruned -> counts as older than any cutoff | Garbage kept forever | `crates/ace-engine/tests/maintenance.rs` | maintenance differential run | implemented |
| `M29` | 29 | PM | `root.json` rewritten for another root keeps its `createdAt` -> `createdAt = now` | Wrong age | `crates/ace-engine/tests/discovery_location.rs` | maintenance differential run | implemented |
| `M32` | 32 | PM | `(C cached)` is the row count before the run -> files reused unchanged | Misleading stderr | `crates/ace-engine/tests/indexer.rs` | stderr not compared | implemented |
| `X1-java` | 38 | PX1 | `@interface` elements dropped -> methods (records, annotation types, enum constants, interface members and constants were fixed in the oracle by `ebfa18c`) | Lost declarations | `tests/golden/fixed/X1-java-members.json` | B1 | implemented (a new bodiless declaration keeps its trailing `;` in the signature, `double area();`; accepted) |
| `X1-cs` | 39 | PX1 | fields and events `<anonymous>`; indexers, operators, destructors dropped -> named symbols | Lost declarations | `tests/golden/fixed/X1-cs-members.json` | B1 | implemented (a new bodiless declaration keeps its trailing `;` in the signature, `record R(int X);`; accepted) |
| `X1-rs` | 40 | PX1 | `impl Shape for Circle` named `Shape`, `impl<T>` anonymous, trait signatures and `macro_rules!` dropped -> `impl Circle` (signature `impl Shape for Circle`, owner A4), trait functions, macros | Wrong names, lost declarations | `tests/golden/fixed/X1-rs-impls.json` | B1 | implemented (a new bodiless declaration keeps its trailing `;` in the signature, `fn area(&self) -> f64;`; accepted) |
| `X1-go` | 41 | PX1 | `var (...)`, grouped `type (...)`, `X, Y int`, embedded fields lost or anonymous -> one symbol per name | Lost declarations | `tests/golden/fixed/X1-go-groups.json` | B1 | implemented |
| `X1-php` | 42 | PX1 | enum cases are not symbols -> constants under the enum | Lost declarations | `tests/golden/fixed/X1-php-*.json` | B1 | implemented (signature `case Hearts;` keeps its `;`; accepted) |
| `X1-py` | 43 | PX1 | `elif` bodies, tuple and chained targets, `type` aliases dropped -> symbols | Lost declarations | `tests/golden/fixed/X1-py-*.json` | B1 | implemented |
| `X1-scss` | 44 | PX1 | `$variables` are not symbols -> variables | Lost declarations | `tests/golden/fixed/X1-scss-*.json` | B1 | implemented |
| `X1-css` | 45 | PX1 | rules inside `@layer`, `@container` dropped -> selectors | Lost declarations | `tests/golden/fixed/X1-css-*.json` | B1 | implemented |
| `X2-php` | 42 | PX2 | bogus `A\` import and empty-name reference from `use A\{B, C,}`; no references for class names in `extends`, `implements`, type hints, `X::y()` -> no bogus rows; usage references | Wrong and missing references | `tests/golden/fixed/X2-php-*.json` | B1 | implemented |
| `X2-scss` | 44 | PX2 | references named `-` -> references without a letter, digit, `_` or `$` are dropped (all languages) | Bogus references | `tests/golden/fixed/X2-scss-*.json` | B1 | implemented |
| `X2-decl` | 46 | PX2 | parameter names, keyword-argument names, Python/Go assignment targets and Java `var` are usage references -> dropped (owner A3) | Declarations are not usages | `tests/golden/fixed/X2-decl-*.json` | B1 | implemented, wider than the design's list: parameter names are dropped in every grammar, JavaScript and TypeScript included (owner A3) |
| `X3-doc` | 6, 47 | PX3 | a doc comment is rejected unless the line above it is blank -> kept; plain `//` and `#` runs directly after code count too (owner A6) | Every documented member after the first loses its doc | `tests/golden/fixed/X3-doc-adjacent.json` | B1 | implemented, narrower than the design: after a line of code only a block that is one whole comment (not `int a; /* n */` or a regex literal) or a line-comment run without `#` code lines (C# `#region`, JavaScript `#field`) is a doc; accepted |
| `X3-chunk` | 48 | PX3 | a surrogate pair at a 32,767-unit chunk boundary is mis-lexed -> whole text parsed at once | Bogus references, broken literals | `crates/ace-lang/src/registry.rs` unit test | B1 | implemented |
| `E-D1` | embeddings Q1 (defect D1) | M3-C | a stored model not in the registry (e.g. `fake` queried without `ACE_EMBEDDER=fake`, runs M01, M02) is an internal error, exit 1 -> treated as unavailable: notice `ace: embedding model unavailable, using lexical search (run "ace embed")` and lexical results, or `embed_unavailable` exit 5 under `--embed-only` (owner, milestone 3) | An index embedded by the test fake should not crash `query` | milestone 3 (M3-C engine test, M3-E golden overlay of M01/M02) | B2 | planned |
| `E-download` | embeddings Q3 | M3-F1 | `ace embed` is silent while it downloads model files -> one quiet-aware stderr line per fetched file, `[ace] downloading <repo>/<file> (<MB> MB)…` (owner, milestone 3) | A first `embed` otherwise looks hung for the whole download | milestone 3 (M3-F1) | stderr not compared | planned |
| `S1` | none (owner request after the agent trial, `bench/agent-trial`) | trial | `ace search <q>` with a symbol whose name (or last qualified segment) equals `q`, case-insensitively (`--exact`'s notion) returns 20 results, the exact hits plus weak token matches on `command_outcome`, `fn f(command: &str)` and the like -> returns the exact hits plus results scoring within 50 of the top score (`ranking::EXACT_MARGIN`); no exact hit: unchanged. `--all` (accepted only while `S1` is active, shown in the usage strings) returns the full list. Envelope `stats.trimmed` (absent when 0) counts the dropped results; text output ends with `(N weaker matches hidden ...; --all shows them)`. Margin measured on the 97-task trial: exact hits differ from each other by at most 45 (exported 25, path bias 20 per directory), the nearest non-exact result is 95 below (`prefix-name` 900 against 1000). `locate` and `query` were checked and left alone: `locate` has no token-split path matching of this kind and `query` fuses exact-name at 1600 so weak matches already rank far behind | An agent reading a full-identifier search paid for ~19 irrelevant results (about 1.5 KB each) after the one it wanted | `crates/ace-engine/tests/ranking.rs` (`s1_*`), `crates/ace-cli/tests/cli.rs` (`search_trims_to_exact_name_hits_s1`) | B2 (any differing `search` row needs a fire) | implemented |
| `I1` | none (owner request after the agent trial) | trial | `ace inspect` at L0 and the default L1 print no line numbers -> each symbol entry starts with `L<line> ` (its first line); L1 members nested under a container carry theirs after the indent (`  L7 greet(who: string): string`), L0 members inside `-> { ... }` read `L6 name`; L0's owner-less section too. L2 and L3 unchanged (L2 already prints `L<start>-<end>`). The JSON envelope has no separate field: the lines are inside `data.content`, so `stats.estimatedTokens` grows by a few tokens | An agent had to make a second `--level L2` call just to learn where a symbol starts | `crates/ace-engine/tests/inspect_render.rs` (`i1_*`) | B2 | implemented |
| `G1` | none (owner request after the agent trial) | trial | discovery ignores `.gitignore`, so build output and other untracked files are indexed (Comskip working tree: 17,363 files with the oracle's every-file discovery, 394 tracked) -> discovery honours nested `.gitignore` files with negations, `.git/info/exclude` and the global ignore file (`core.excludesFile`, else `$XDG_CONFIG_HOME/git/ignore`) like ripgrep (the `ignore` crate, `=0.4.34`, pure Rust), only inside a Git work tree (a `.git` entry at the root or an ancestor, ripgrep's default). The built-in skips (dot entries, `node_modules`, `dist`, `build`, `vendor`, `target`, ..., `.min`/`.bundle` names) apply on top; order is still by code point. Opt out: `ACE_NO_GITIGNORE=1` or `"respectGitignore": false` in `.ace.json`. No index change: every command re-discovers, so a rule change drops or adds rows on the next run. Fire point: discovery ran with rules inside a Git work tree (over-approximation) | The trial found build output and untracked files in results and a 31 s reindex | `crates/ace-cli/tests/cli.rs` (`discovery_honours_ignore_files_g1`, `ignore_files_need_a_git_work_tree_and_the_global_file_applies_g1`), `crates/ace-engine/tests/discovery_location.rs` (`ignore_aware_*`) | B2 (a differing row needs a fire); not extraction, so no extractor-version suffix | implemented |
| `C1` | none (owner request after the agent trial) | trial | `ace search` and the `Definitions:` block of `ace refs` print a `file:line  [export ]kind name` line and a separate `  signature` line per symbol -> one line, `file:line  [export ]signature` (the `Definitions:` lines keep their two-space indent), e.g. `src/render.ts:260  export function renderText(envelope: CommandEnvelope<unknown>): string`. The signature carries the kind word in most languages (`function f(..)`, `class A`, `pub fn f(..)`); `export ` is added for an exported symbol unless the signature already opens with `export`, `pub` or `public`; a signature that is empty or lacks the symbol's name (a Kotlin `constructor()`) falls back to `kind name  signature`. `--json` is unchanged; `locate` (one path per line), `query` (one head line per result), `ls` and `inspect` already were or stay as they are. Fire point: a compact line was printed | Every search and refs definition restated its kind and name on a line of its own. Layer 1 trial (97 tasks, ace arm, same binary with `ACE_COMPAT=C1` against default): `search` calls 11,831 -> 10,068 bytes (-15%), `refs` calls 64,062 -> 62,556 (-2.4%; its usages dominate), whole trial 562,981 -> 559,712 (-0.6%, `inspect` is 84% of the bytes); recall 0.807 -> 0.808 (one callers task gained a file the 30 KB cap used to cut off), recall@10f and first-hit call unchanged | `crates/ace-cli/src/render.rs` (`compact_symbol_lines_*`, `search_text_*`, `refs_text_*`), `crates/ace-cli/tests/cli.rs` (`search_and_refs_print_one_line_per_symbol_c1`) | B2 (a differing `search` or `refs` text row needs a fire) | implemented |
| `Q8` | none (owner request after the agent trial) | trial | `ace query` scores a symbol or file only when it matches `required_semantic_hits` of the query's semantic tokens (2 once the query has 3 or more) -> an entry that matches at least one token but fewer than that is kept as backfill: its score is divided by 10 (`BACKFILL_DIVISOR`; a one-token entry tops out near 180 against 380 for the weakest gated file match), so every gated entry ranks before every backfill entry and the order inside each group is unchanged. Only entries that matched no token are still dropped. `--exact` is unaffected. Fire point: a backfill entry was selected. A natural-language question of four content words usually has one word in the code (`bottom` of `frame_mask.h`) and the gate dropped the file, often every result (`not_found`) | Layer 1 concept tasks (20, `ace` arm, `--max 8`): `query` returned nothing for 6 of 20 and the truth file was lost to the gate in Comskip-concept-mask, RustCorpus-concept-subject and others. With `Q8` alone concept recall 0.40 -> 0.44 (recall@10f the same) at precision 0.28 -> 0.19 (more files returned); other task kinds unchanged | `crates/ace-engine/tests/query.rs` (`q8_*`), `crates/ace-cli/tests/cli.rs` (`query_backfills_*_q8_q9`) | B2 (any differing `query` row needs a fire) | implemented |
| `Q9` | none (owner request after the agent trial) | trial | `ace query` seeds candidate files from full-text matches (whole words only, so `database` does not match the name `initDatabase`), the file path and the imports, but scores symbols by substring -> a file with a symbol whose name contains a query token (`LIKE %token%`, one pass per token) is also a candidate, with no seed score, reason or token (as `Q1`). Only when something already seeded (the all-files fallback decision is the oracle's). Fire point: such a file's entry was selected. Cost: one scan of the symbols table for all tokens plus scoring the extra candidates (a four-word query on the 4,500-file CppCorpus index, CLI median of 20: 142 ms -> 208 ms; nothing measurable on the small corpora) | Comskip-concept-savedlogo: the logo code is in `CheckStationLogoEdge` and `station` is one word in a camelCase name nothing seeded | with `Q8` and `Q9` concept recall 0.40 -> 0.46 (recall@10f 0.40 -> 0.46), precision 0.28 -> 0.20; definition, callers, impact, structure and disambig unchanged (recall 1.00 / precision 0.90 for definition), tests recall 0.67 unchanged with precision 0.21 -> 0.14 | `crates/ace-cli/tests/cli.rs` (`query_backfills_*_q8_q9`) | B2 | implemented |

## 3. Item index (`defect-fixes-design.md` section 1)

| Items | Outcome |
|---|---|
| 1, 2, 3, 5, 7, 14 | `Q1`, `Q2` (2 and 3), `Q5`, `Q7`, `Q14` |
| 4 | LEAVE (owner A1): a file result keeps showing its symbols after it |
| 6 | merged into 47 (`X3-doc`) |
| 8, 9, 50 | `A50` (owner A5: `--max=` is a usage error) |
| 16 | `A16` |
| 17 | `M17` (remainder; the cwd refusal is shipped, table 1) |
| 19, 20, 21, 24, 34, 35 | shipped, table 1 |
| 23 | `M23` (owner A2: warn, delete nothing) |
| 25, 28, 29, 32 | `M25`, `M28`, `M29`, `M32` |
| 38 to 45 | `X1-java`, `X1-cs`, `X1-rs`, `X1-go`, `X1-php` and `X2-php`, `X1-py`, `X1-scss` and `X2-scss`, `X1-css` |
| 46 | `X2-decl` (owner A3: drop) |
| 47, 48 | `X3-doc` (owner A6: plain comments included), `X3-chunk` |
| 49 | this file (packet P0) |
| 54 | queued features, table 1 last row |
| 10, 11, 12, 13, 15, 18, 22, 26, 27, 30, 31, 33, 36, 37, 51, 52, 53 | LEAVE (reasons in the design, section 4); not deviations |

## Default embedding batch size is 16, not 1

Contract section 3.2 and the Node CLI default to one text per model call. `ace benchmark` on a 16-thread CPU (arctic-xs, q8, 512 symbols) gave 609, 1119, 1451, 1587, 1438, 1122 and 603 symbols/s at batch 1, 4, 8, 16, 32, 64 and 128. The Rust default is 16 (`DEFAULT_EMBED_BATCH_SIZE`); `--batch-size`, `embedBatchSize` and `ACE_EMBED_BATCH_SIZE` still override it. The golden replay (`embed_golden.rs`) sets `ACE_EMBED_BATCH_SIZE=1` so the recorded `batch 1` summaries still compare. Measured on one machine only; GPU devices want much larger batches and should set one explicitly or use `auto`.
