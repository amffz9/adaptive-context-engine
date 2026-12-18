# ACE release roadmap

The daemon is opt-in. Portable archives target Windows and Linux x64. Existing indexes rebuild on first use after the extractor changes.
The original daemon implementation passed workspace checks on Windows, macOS and Linux.

## Release decisions

| Decision | What needs to happen first |
| --- | --- |
| Distribute binaries | Publish only tested packages with checksums and notices. |
| Enable the daemon by default | Complete the rollout checks in section 1 on all three platforms, including Windows auto-start on stable Rust. |

The December 17 Windows runs at `cd57017` passed formatting, workspace Clippy
and workspace tests on Rust 1.100, plus workspace tests on 1.101.0-beta.7.
Real-model CPU, DirectML and cancellation checks also passed locally.
See the [changelog](../CHANGELOG.md) for behavior changes and the
[backlog](../TODO.md) for optional features.

## 1. Stabilize the daemon

Use [the rollout measurements and limits](query-daemon.md#10-verification-by-measurement)
for comparisons. Record commit, compiler, OS, hardware, provider, power policy, corpus
and cold/warm state with each result. Keep WSL2 results separate from native Linux.

1. **Idle release implemented.** The daemon and standalone `ace mcp` close unused
   repositories after five minutes (`ACE_DAEMON_REPO_IDLE_MS`). Reopen cost
   (2026-12-17, CppCorpus, 4,318 files, release build, `search`): 135-139 ms for
   the first command after a release, against 87-91 ms warm and 134 ms one-shot, so a
   reopen costs about one one-shot command. No tuning needed.
2. **Watcher changes implemented.** ACE checks external ignore files and retries
   incomplete walks. The five-minute full walk remains the fallback. A file that stays unreadable forces a walk on every command,
   and a same-size ignore-file rewrite within one timestamp step waits for the fallback.
3. **Windows startup partially verified.** Checked 2026-12-17 on 1.101.0-beta.7: the workspace suite passes and the eight
   `autostart` tests run (sixteen first commands start one daemon, back-off, tree kill,
   replaced executable); it also passes on 1.100 with the fallback. Open: stable 1.101
   is not out, pipe EOF and terminal close were not tried by hand, and the first
   command with and without the copied image is not timed.
4. **Power policy.** Repeat rebuild and embedding measurements under normal Windows
   defaults and process-local opt-out for daemon and worker. Compare wall time, CPU
   and foreground responsiveness on AC and battery. Keep the OS default pending
   evidence. Offer an explicit process-local override if the gain holds. Avoid
   machine-wide changes. Previous opt-out timings cannot establish default performance.
   Measured 2026-12-17 (`bench/ace_bench.py`, `workloads-mcp.json`, AC power, another
   program using 4-5 of 16 cores throughout, so approximate; medians, ms):

   - `reindex` CppCorpus: one-shot 9,360; daemon 7,398; daemon opted out 7,336.
   - `reindex` this repository: one-shot 530; daemon 328; daemon opted out 311.
   - `embed --force` this repository (2 samples): one-shot 5,700; daemon 4,634; daemon
     opted out 3,784.

   The rebuild shows no gain from the opt-out; the embed is about 18% faster with it on
   two samples. The one-shot runs had the most background load. Not measured: battery,
   CPU time, foreground responsiveness. Keep the OS default; repeat the embed row on an
   idle machine before offering an override.
5. **Platform checks.** The workspace matrix runs on pull requests. Manual CI on
   the default branch can also run CPU model and cancellation checks.
   Exercise CoreML separately on macOS, compare repeated and fresh rankings and record any drift.
   Verify signed image launch, relative sockets, terminal close and FSEvents under
   churn on macOS. Keep full walks until event ordering is established. Run native
   Linux and live sandbox cases listed in [Open](query-daemon.md#open), including
   denied cache/socket access and GPU fallback. CI alone cannot establish these.

Switch the default in a separate change only after step 2.7 passes on all three platforms and Windows
auto-start works on stable. Update help fixtures, README, skill and changelog together.
Verify forced one-shot mode and rollback by reverting the default switch.

## 2. Ship a reproducible package

The v3.0.0 packaging scripts target Windows x64 and Linux x64. They require Python 3 and
an authenticated GitHub CLI to collect pinned upstream licenses on the first build.
Use a CARGO_HOME outside your home folder before building. The packager rejects
local home paths embedded in the executable, including UTF-16 paths.
Local checks cover archive extraction, search, real-model hybrid queries and daemon
shutdown without Cargo on PATH. Windows checks also cover failed checksum rejection,
installation and rollback. A fully clean host and cross-version upgrade still need testing.
Run the Windows installer checks in a separate shell from the portable smoke test.
Version tags matching the Cargo version trigger packaging, verification and publication.
Existing releases are skipped. ARM and macOS packages still need native verification.

## 3. Extraction implemented

- Lowercase `.c` uses the C++ grammar with C-specific recovery. Uppercase `.C`
  and headers retain C++ behavior. See [coverage and limitations](../docs/language-test-coverage.md).
- Added Rust, C#, Bash and SCSS imports, plus C# and TypeScript interface members.
  Macro rule changes now trigger re-extraction only for C-family files.
- The Windows CppCorpus comparison indexed 4,318 files in both builds.
  Symbol counts rose from 143,383 to 145,775. The three spot checks passed.
  Counts alone do not establish accuracy across the corpus.

## 4. Measure agent improvements

The [agent setup command](../README.md#set-up-codex-or-claude-code) now handles
Codex and Claude Code configuration. Verify skill discovery and sandbox access
in fresh agent sessions before release. File checks alone cannot confirm either.

The [completed trial](agent-trial-hard-tasks.md) supports pooled non-literal gains.
Literal controls lost 631 fresh tokens on average. Keep exact literal tools available.
Add independent H7 examples, known-negative H5 repositories and H8 sessions with a
shared budget. Before H3, time warm isolated forks and keep dependencies and build
outputs outside searched roots (F14). Freeze binary hash, corpus, split and scoring
before a new paid run. Use fresh held-out tasks for changes informed by previous misses.

Built: `ace inspect a b c` and `ace inspect -` (paths from stdin) with ordered
per-file errors, an ~8,000-token bound and unchanged single-file output, and
`ace grep --count` / `--compact`, each with daemon and MCP parity (`ace_inspect`
`files`, `ace_grep` `count`/`compact`). Measured on this repository (debug build,
`--quiet`, bytes of stdout; no agent runs):

| Chain | Before | After |
| --- | --- | --- |
| Inspect 4 files (L1) | 4 calls, 5,273 B | 1 call, 5,285 B |
| `locate ace-engine/src/commands`, then L0 of its 20 files | 21 calls, 16,380 B | 2 calls (`locate` piped to `inspect -`), 15,695 B |
| `grep envelope` (355 hits, 65 files; `--max` 50) | blocks 7,867 B | compact 7,172 B; count 1,973 B |
| `grep store_error` (133 hits, 27 files) | blocks 3,761 B | compact 3,736 B; count 1,199 B |

Several files save calls, not bytes: each file prints what a one-file call prints.
Compact saves the definition lines (1% for `store_error`, 31% for `fn main`); a flat
`file:line: text` form printed more than the blocks (5,589 B for `store_error`)
because it repeats the path. Count is the large cut when the question is "where, and
how much". `refs` and `search` already print one line per hit, so they took no mode.
Whether fewer calls lower an agent's fresh tokens needs a paid run (per-call
overhead is not measured here).

Open: locate globs using existing scope semantics; explain as a bounded refs plus
inspect composition; diff comparing two Git trees without switching the checkout
(renames, overloads, untracked files). Each needs parity across CLI, daemon and
applicable MCP paths.

## 5. Maintenance

Work through [known debt](../docs/code-standards.md#known-debt) by touched crate.
Snapshot JSON before typing outputs or splitting dispatch. Test numeric boundaries
before enabling cast lints. Stress cancellation and shutdown before replacing polling
with blocking waits. Defer incremental parsing until profiles show parsing dominates.
Keep colors out of pipes and JSON, and generate shell completions from command metadata.
