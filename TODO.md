# ACE Improvement TODO

See the [release roadmap](plans/roadmap.md) for sequencing, decisions and verification.

## Output Improvements

- [ ] Add terminal colorization to text output (file paths, symbol names, scores, section headers)
- [ ] Add color to "Next:" suggestion lines to make them visually distinct
- [ ] Show token savings percentage inline with `inspect` results (currently only in `stats`)
- [x] Add a `--compact` flag for tighter output when browsing many results (`grep --compact`)
- [ ] Include match highlighting in `search`/`query`/`locate` results (bold or underline the matched portion)
- [ ] Add elapsed time to text output (currently only in JSON envelope `stats.cacheElapsedMs`)
- [x] Add a `--count` flag to show only result counts without full output (`grep --count`)
- [ ] Include file-level doc comments or leading comments in L1 output for better context

## Usage Improvements

- [ ] Support `ace inspect <file> --level L2` without `--symbol` by auto-selecting top-level exports
- [ ] Add shell completions (bash/zsh/fish) for commands, flags, and file paths
- [x] Support piping file lists into commands (`git diff --name-only | ace inspect -`)
- [ ] Add `ace diff` command to show symbols added/removed/changed between two commits or branches
- [ ] Support glob patterns in `locate` (e.g., `ace locate "src/**/*.test.ts"`)
- [ ] Add `--interactive` / `-i` mode for browsing results and drilling down
- [x] Support multiple files in `ace inspect` (e.g., `ace inspect src/a.ts src/b.ts`)
- [ ] Add `ace explain <symbol>` that combines refs + inspect to show full context of a symbol
- [ ] Allow `--from` to accept the current file from `$ACE_FROM` env var for editor integration
- [ ] Support default flags in `.ace.json`

## Tree-Sitter / Indexing Improvements

- [ ] Add incremental parse support — re-parse only changed byte ranges using tree-sitter's edit API
- [ ] Add `--watch` flag to `reindex` that keeps the process alive and updates on file changes

## Error Handling & Edge Cases

- [ ] Better error message when running outside a git repo without `--root`
- [ ] Handle symlinks and monorepo structures with multiple roots

## Extraction gaps

- [ ] `.c` files (headers already use the C++ grammar)
- [ ] Upper-case extensions on Linux
- [x] JavaScript and CSS inside HTML `<script>` and `<style>` blocks
- [ ] Import records for Rust `use`, C# `using`, Bash `source` and SCSS `@use` / `@forward`
- [ ] C# and TypeScript interface members
- [ ] Re-extract only C-family files when the macro rules change

## Code debt

See "Known debt" in [docs/code-standards.md](docs/code-standards.md).

## Release

- [ ] Release workflow: binaries for Linux x64/arm64, macOS arm64/x64 and Windows x64
- [ ] Install script and third-party licence notices for the bundled dependencies
