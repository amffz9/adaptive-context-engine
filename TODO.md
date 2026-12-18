# ACE feature backlog

These ideas are unprioritized. See the [release roadmap](plans/roadmap.md) for
blockers and verification, the [changelog](CHANGELOG.md) for completed work,
and [known debt](docs/code-standards.md#known-debt) for maintenance.

## Output Improvements

- [ ] Add terminal colorization to text output (file paths, symbol names, scores, section headers)
- [ ] Add color to "Next:" suggestion lines to make them visually distinct
- [ ] Show token savings percentage inline with `inspect` results (currently only in `stats`)
- [ ] Include match highlighting in `search`/`query`/`locate` results (bold or underline the matched portion)
- [ ] Add elapsed time to text output (currently only in JSON envelope `stats.cacheElapsedMs`)
- [ ] Include file-level doc comments or leading comments in L1 output for better context

## Usage Improvements

- [ ] Support `ace inspect <file> --level L2` without `--symbol` by auto-selecting top-level exports
- [ ] Add shell completions (bash/zsh/fish) for commands, flags, and file paths
- [ ] Add `ace diff` command to show symbols added/removed/changed between two commits or branches
- [ ] Support glob patterns in `locate` (e.g., `ace locate "src/**/*.test.ts"`)
- [ ] Add `--interactive` / `-i` mode for browsing results and drilling down
- [ ] Add `ace explain <symbol>` that combines refs + inspect to show full context of a symbol
- [ ] Allow `--from` to accept the current file from `$ACE_FROM` env var for editor integration
- [ ] Support default flags in `.ace.json`

## Tree-Sitter / Indexing Improvements

- [ ] Add incremental parse support — re-parse only changed byte ranges using tree-sitter's edit API
- [ ] Add `--watch` flag to `reindex` that keeps the process alive and updates on file changes

## Error Handling & Edge Cases

- [ ] Better error message when running outside a git repo without `--root`
- [ ] Handle symlinks and monorepo structures with multiple roots
