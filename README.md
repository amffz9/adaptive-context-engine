# Adaptive Context Engine (ACE)

A CLI tool that gives AI coding agents efficient, multi-level codebase
retrieval using tree-sitter AST parsing. Instead of reading entire files,
agents run `ace inspect` and get only what they need — typically saving
85–95% of context tokens.

## Why CLI instead of MCP?

Every AI coding agent already knows how to run shell commands. No config
files, no running daemon, no protocol handshake. The agent just runs
`ace inspect src/auth.ts` via Bash and reads stdout. Works today with
Claude Code, Cursor, Codex — anything with a terminal.

The index is cached to disk (`.ace-index.json`), so subsequent runs only
re-parse changed files. Cold start on a 5K-file project is ~2-3 seconds.
Warm cache hit is near-instant.

## Install

```bash
git clone <this-repo>
cd adaptive-context-engine
npm run setup     # install, build, and npm link
```

Run the test suite with:

```bash
npm test
```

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

# Full file (use sparingly)
ace inspect src/auth/oauth.ts --level L3

# Search for symbols across the codebase
ace search authenticate

# Trace where a symbol is defined and imported
ace refs OAuthClient

# Scout a directory
ace ls src/auth

# Codebase stats and token savings
ace stats

# Force full reindex
ace reindex
```

By default, ACE scopes itself to the nearest Git repo root. Use `--root`
or `ACE_ROOT` to override that when you want to target a different path.

## Retrieval levels

| Level | What you get | Cost |
|-------|-------------|------|
| **L0** | File metadata + symbol names | ~20–50 tokens |
| **L1** | Signatures, imports, types (DEFAULT) | ~50–200 tokens |
| **L2** | Full source of named symbols only | ~100–1,000 tokens |
| **L3** | Entire file | ~500–25,000 tokens |

## Setup with Claude Code

**1. Add to your project's CLAUDE.md:**

```markdown
## Code Navigation

This project uses `ace` (Adaptive Context Engine) for efficient code reading.

### Rules
- Run `ace inspect <file>` instead of using the Read tool. It returns
  signatures by default, which is usually enough to understand a file.
- Only escalate to `ace inspect <file> --level L2 --symbols name1,name2`
  when you need to see implementation details of specific functions.
- Use `ace search <name>` instead of grep when looking for function/class
  definitions.
- Use `ace refs <name>` to trace imports before reading caller files.
- Use the built-in Read tool only for non-code files (JSON, YAML, markdown, etc.)
```

**2. That's it.** No MCP config, no daemon, no settings.json changes.
Claude Code will run `ace` via Bash just like it runs `grep` or `cat`.

## Supported languages

TypeScript, TSX, JavaScript, JSX, HTML, CSS, SCSS, PHP, Python, Bash, Rust, Go, Java.

Adding more: install the tree-sitter grammar package and add its node
types to `src/parser.ts`.

## How it works

```
Agent runs: ace inspect src/auth/oauth.ts
                    │
          ┌─────────▼──────────┐
          │    Load disk cache  │  (.ace-index.json)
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
is serialized to JSON for persistence across runs.

## Compared to reading files directly

A typical scenario: agent needs to understand the auth system, then edit
the refresh flow.

| Step | Raw file reads | With ACE |
|------|---------------|----------|
| Explore auth/ | 6 files → ~14,200 tokens | `ace ls` + `ace inspect` → ~800 tokens |
| Find refresh logic | (already loaded) | `ace search refresh` → ~100 tokens |
| Understand callers | 3 more files → ~6,800 tokens | `ace refs refresh` → ~150 tokens |
| Edit the method | (in context) | `ace inspect --level L2 --symbols refresh` → ~200 tokens |
| **Total** | **~21,000 tokens** | **~1,250 tokens** |

## Notes

- Add `.ace-index.json` to your `.gitignore`.
- The index only covers files with supported language extensions.
  Non-code files (configs, docs) still need the standard Read tool.
- Root precedence is: `--root`, then `ACE_ROOT`, then nearest Git root,
  then `cwd` if no Git repo is found.
- The budget tracker in the retrieval module is advisory — it prints
  warnings when you're reading at a level higher than recommended
  given how many tokens have been served this session.
- Short aliases work: `ace i`, `ace s`, `ace r`, `ace l`.

## License

MIT
