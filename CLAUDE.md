## Code Navigation

This repository uses `ace` (Adaptive Context Engine) for code discovery and targeted reads.

If your runtime supports Codex skills and the `ace-code-navigation` skill is installed, use it.
Regardless of skill availability, follow the rules below.

### Rules

- Prefer `ace` for supported code files instead of raw file reads.
- Start with `ace inspect <file>` at the default level before escalating to broader reads.
- Use `ace inspect <file> --level L0` when you only need a symbol list or quick scout.
- Use `ace inspect <file> --level L2 --symbols name1,name2` when you need the implementation of specific symbols.
- Use `ace search <name>` instead of grep when looking for definitions.
- Use `ace refs <name>` before reading callers or importers.
- Use `ace ls <dir>` or `ace stats` to understand unfamiliar areas before opening files directly.
- Only fall back to raw file reads or grep for unsupported file types, config/docs, or when `ace` cannot answer the question.

### Notes

- ACE auto-detects the nearest Git repo root by default.
- Override the root with `--root <path>` or `ACE_ROOT` when needed.
- Supported languages in this repo include TypeScript, JavaScript, HTML, CSS, SCSS, PHP, Python, Bash, Rust, Go, and Java.
