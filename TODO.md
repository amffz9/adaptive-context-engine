# ACE Improvement TODO

The [2026-10-12 correctness and performance plan](FIX_PLAN_2026-10-12.md) covers the reported bugs, profiling results, service architecture, Go migration options, and parser alternatives. It is a draft for review.

The [2026-10-12 work plan](WORK_PLAN_2026-10-12.md) is the ordered checklist of queued work: CI, index location, a full baseline, the persistent service, retrieval quality, and the Rust decision.

## Output Improvements

- [ ] Add terminal colorization to text output (file paths, symbol names, scores, section headers)
- [ ] Add color to "Next:" suggestion lines to make them visually distinct
- [ ] Show token savings percentage inline with `inspect` results (currently only in `stats`)
- [ ] Add a `--compact` flag for tighter output when browsing many results
- [ ] Include match highlighting in `search`/`query`/`locate` results (bold or underline the matched portion)
- [ ] Add elapsed time to text output (currently only in JSON envelope `stats.cacheElapsedMs`)
- [ ] Show symbol kind (function, class, constant, etc.) as a tag/badge in search and query results
- [ ] Improve `refs` output grouping — visually separate definitions, imports, and usages with headers
- [ ] Add a `--count` flag to show only result counts without full output
- [ ] Include file-level doc comments or leading comments in L1 output for better context

## Usage Improvements

- [ ] Support `ace inspect <file> --level L2` without `--symbol` by auto-selecting top-level exports
- [ ] Add shell completions (bash/zsh/fish) for commands, flags, and file paths
- [ ] Support piping file lists into commands (e.g., `git diff --name-only | ace inspect --stdin`)
- [ ] Add `ace diff` command to show symbols added/removed/changed between two commits or branches
- [ ] Support glob patterns in `locate` (e.g., `ace locate "src/**/*.test.ts"`)
- [ ] Add `--interactive` / `-i` mode for browsing results and drilling down
- [ ] Support multiple files in `ace inspect` (e.g., `ace inspect src/a.ts src/b.ts`)
- [ ] Add `ace explain <symbol>` that combines refs + inspect to show full context of a symbol
- [ ] Allow `--from` to accept the current file from `$ACE_FROM` env var for editor integration
- [ ] Add config file support (`.acerc` or `ace` field in `package.json`) for default flags

## Tree-Sitter / Indexing Improvements

- [ ] Expose file-watching via tree-sitter for live index updates instead of stale cache + reindex
- [ ] Add incremental parse support — re-parse only changed byte ranges using tree-sitter's edit API
- [ ] Show a warning when the index is stale (file modified after last index timestamp)
- [ ] Add `--watch` flag to `reindex` that keeps the process alive and updates on file changes
- [ ] Index doc comments and associate them with their symbols for richer L1 output

## Error Handling & Edge Cases

- [ ] Graceful handling when tree-sitter binary is missing (clear install instructions)
- [ ] Better error message when running outside a git repo without `--root`
- [ ] Warn when `.ace-index.json` is not in `.gitignore`
- [ ] Handle symlinks and monorepo structures with multiple roots
