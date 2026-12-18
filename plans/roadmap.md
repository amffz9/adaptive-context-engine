# ACE release roadmap

Review of query-daemon at 2e8d054, 2026-12-17. These are proposed acceptance criteria.
Keep the daemon opt-in while validating it. Packaging can proceed independently.

## 1. Stabilize the daemon

Use [the rollout measurements and limits](query-daemon.md#10-verification-by-measurement)
for comparisons. Record commit, compiler, OS, hardware, provider, power policy, corpus
and cold/warm state with each result. Keep WSL2 results separate from native Linux.

1. **Release idle repositories.** Start with five idle minutes, measured from last
   completed use. Reuse the repository pool's eviction checks under its lock. Skip
   active jobs, refreshes, waiters and checked-out stores. Detach eligible entries
   atomically, close the watcher and store before releasing the in-use mark, and
   prevent reopening during teardown. Test with a controllable clock, concurrent
   checkout at expiry, another busy repository, Windows parent rename, and an edit
   while closed that must appear on first reopen. Measure reopen cost before tuning.
   Built (1b8e11b, `ACE_DAEMON_REPO_IDLE_MS`). A standalone `ace mcp` releases too (a
   timer thread), and the knob is in `ace --help` and the status file. Reopen cost
   (2026-12-17, CppCorpus, 4,318 files, release build, `search`): 135-139 ms for
   the first command after a release, against 87-91 ms warm and 134 ms one-shot, so a
   reopen costs about one one-shot command. No tuning needed.
2. **Bound stale results.** Add fixtures for an ancestor ignore edit, creation of
   Linux Git info/exclude after startup and recovery of unreadable files. Compare
   each with a full walk. Invalidate on observable changes, retry incomplete walks
   and retain the five-minute fallback for unobservable changes. Document the bound.
   Built (ab3905c). Open: a file that stays unreadable forces a walk on every command,
   and a same-size ignore-file rewrite within one timestamp step waits for the fallback.
3. **Windows startup.** The installed 1.100 compiler exercises the fallback.
   Test both sides of the compiler gate. On the enabled build verify pipe EOF,
   terminal close, simultaneous first clients, launch failure and back-off. Measure
   first command with and without the copied image. Preserve older compiler support.
   Checked 2026-12-17 on 1.101.0-beta.7: the workspace suite passes and the eight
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
5. **Platform checks.** Run the workspace matrix on a PR. After the workflow is on
   the default branch, manual CI can also run CPU model and cancellation checks.
   Run the full real_embed suite locally on DirectML hardware. Exercise CoreML
   separately on macOS, compare repeated and fresh rankings and record any drift.
   Verify signed image launch, relative sockets, terminal close and FSEvents under
   churn on macOS. Keep full walks until event ordering is established. Run native
   Linux and live sandbox cases listed in [Open](query-daemon.md#open), including
   denied cache/socket access and GPU fallback. CI alone cannot establish these.

Merge the opt-in branch after review and green workspace checks. Switch the default
in a separate change only after step 2.7 passes on all three platforms and Windows
auto-start works on stable. Update help fixtures, README, skill and changelog together.
Verify forced one-shot mode and rollback by reverting the default switch.

## 2. Ship a reproducible package

Build locked release artifacts on native Linux x64/arm64, macOS arm64/x64 and
Windows x64. First prove ONNX Runtime availability for each target. Inspect dynamic
dependencies and stage required libraries beside the executable with tested loader
paths. Inventory Rust and bundled native licenses, confirm the MIT copyright holder
and add the missing root license and notices before distribution.

Produce checksums and archives in a dry run. On clean hosts without Cargo, unpack
outside the checkout, test help, indexing, hybrid query, daemon stop and upgrade
with a running daemon. Verify a corrupt archive is rejected. Installers should
select OS/architecture, verify checksums before extraction, stage in a user-owned
directory and restore the previous version on failed smoke tests. Publish only
tested artifacts from a version tag matching Cargo metadata.

Status (scripts and workflow written; nothing published):

- Proven on Windows x64 (this machine, MSVC, Rust 1.100): `scripts/package.ps1` locked build,
  dumpbin dependency check (ONNX Runtime is linked statically; only `DirectML.dll` ships beside
  `ace.exe`, the VC++ runtime is a prerequisite), zip and `.sha256` (byte-identical on a second
  packaging run); `scripts/dry-run.ps1` from an unpacked archive with no cargo on PATH and a fresh
  home: help, index, lexical query, daemon run/status/stop, corrupt archive rejected, hybrid query
  with a copied model; `scripts/install-test.ps1`: fresh install, upgrade, corrupt archive,
  failed smoke test with rollback.
- Not proven on Windows: upgrade with a running daemon (the daemon runs from a copy in the cache
  and the installer does not stop it; not exercised), `ace` auto-start of the daemon (needs Rust
  1.101), a clean host without the VC++ runtime, Windows arm64 (not in the matrix), the
  workflow itself (never run on GitHub), model download over the network.
- Unverified: Linux x64/arm64 and macOS arm64/x64 (`scripts/package.sh`: syntax-checked with
  `sh -n` only; the dependency allowlist for ldd/otool is a guess), ONNX Runtime availability for
  those targets, a POSIX installer (none exists).
- Open before distribution: confirm the copyright holder in `LICENSE`; vendored
  `tree-sitter-scss` has no upstream license file; check ONNX Runtime's bundled third-party notices
  and the DirectML redistribution terms (see `THIRD-PARTY-NOTICES.md`).

## 3. Improve extraction with fixtures first

- Compare the existing C++ grammar against C fixtures covering macros, typedefs,
  designated initializers and function pointers before choosing a dedicated C parser.
  Test extension handling on case-sensitive systems, preserving the C++ meaning of
  uppercase .C. Check discovery, direct inspect and reindex together.
- Add import fixtures for grouped and aliased Rust use, C# global/static using,
  Bash source and SCSS use/forward. Preserve unresolved dynamic paths. Test C# and
  TypeScript interface overloads, properties and source spans. Update coverage and
  extraction version so old indexes refresh. Verify macro changes only invalidate
  affected C-family files and dependencies before narrowing invalidation.

## 4. Measure agent improvements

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
| `locate ace-engine/src/commands`, then L0 of its 20 files | 21 calls, 16,380 B | 1 call (`\| ace inspect -`), 15,695 B |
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
