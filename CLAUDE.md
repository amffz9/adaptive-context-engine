## Code Navigation

This repository uses `ace` (Adaptive Context Engine) for code discovery and targeted reads.

If your runtime supports Codex skills and the `ace-code-navigation` skill is installed, use it.
Regardless of skill availability, follow the rules below.

### Rules

- Prefer `ace` for supported code files instead of raw file reads.
- Start with `ace query <concept>` when you know the behavior you want
  but not the symbol or file name yet.
- Use `ace locate <path-fragment>` when you know or suspect the file path or basename.
- Run `ace embed` once per repo (it is incremental afterwards) so `ace query` can use embeddings.
- `ace query` is hybrid (lexical + embedding) once embeddings exist — use it for concept questions; use `ace search` for known identifiers. Add `--no-embed` for lexical-only results.
- Use `ace search <name>` when you already know the identifier.
- Use `ace refs <name>` before reading callers, importers, or re-exports. It shows each call site's source line and enclosing symbol, grouped by file, so the callers usually need no further reads. It also lists member accesses (`obj.method()`, `p->draw()`, `Foo::bar()`) under "Member references" (JSON kind `member`). When the exact name matched, names that only contain it are hidden; `--all` shows them. `ace refs a b c` checks several names in one call (one section each, and a name with no references says so), e.g. to find which functions are unused. `ace refs Type::method` narrows a common method name (`new`, `close`) to that type: its definition, calls written `Type::method`, and calls on `self` inside the type; other calls are counted.
- Use `ace grep <text>` for exact strings, log or error messages, and comments; hits are listed under the definition that encloses them, shown as its line range and signature, so the definition line needs no further read. `--regex` and `--ignore-case` (`-i`) widen it; `-C N` (or `-A`/`-B`, at most 10) adds context lines around each hit. `--count` (`-c`) prints only how many lines match per file, and `--compact` leaves out the definitions: use them when a text has many hits.
- Start with `ace inspect <file>` at the default level before escalating to broader reads.
- Inspect several files in one call: `ace inspect a.rs b.rs c.rs` (same flags for each, output in that order, about 8,000 tokens at most), or pipe paths in with `-`: `ace locate auth --quiet | ace inspect - --level L0`.
- Use `ace inspect <file> --level L0` when you only need a symbol list or quick scout.
- Use `ace inspect <file> --level L2 --symbol name1 --symbol name2` when you need the implementation of specific symbols.
- Use `--kinds` to narrow broad reads or searches to symbol classes like `class`, `method`, `property`, `constant`, `function`, or `variable`.
- Use `--from <path>` to bias `locate`, `search`, `refs`, and `query` toward the area you are already working in.
- Use `--in <path|glob>` (repeatable) on `search`, `refs`, and `grep` to keep only results under a directory or matching a glob (`crates/core`, `tests`, `*.rs`, `src/**/net`).
- Use `--json` when you need stable machine-readable output and `--quiet` to suppress indexing logs on stderr.
- Use `ace ls <dir>` or `ace stats` to understand unfamiliar areas before opening files directly.
- Use `ace ls --tree` for a recursive view of all subdirectories with symbol and token counts.
- Only fall back to raw file reads or grep for unsupported file types, config/docs, or when `ace` cannot answer the question.

### Notes

- ACE auto-detects the nearest Git repo root by default.
- Override the root with `--root <path>` or `ACE_ROOT` when needed.
- ACE indexes more than just functions and classes; it also surfaces constants, globals, and class properties when the language grammar exposes them.
- If you are unsure about current flags or examples, run `ace --help` or `ace inspect` with no file to see usage.
- Supported languages in this repo include TypeScript, JavaScript, HTML, Svelte, CSS, SCSS, PHP, Python, Bash, Rust, Go, Java, Kotlin, C#, C++, SQL, JSON, and YAML.
- For C++, out-of-line definitions are indexed under their qualified name (`Widget::draw`); `search`, `refs`, and `--symbol` accept either the bare name (`draw`) or the qualified one. Header declarations are `method`s; out-of-line bodies are `function`s (except ctors/dtors).
- Global flags (`--root`, `--json`, `--quiet`) may appear before or after the command.
- `#define`s are indexed as kind `macro` (`--kinds macro`). Macros that wrap C++ declarations and break parsing can be listed in `.ace.json` (`ignoreMacros`); empty/identity macros defined in-repo are stripped automatically.
