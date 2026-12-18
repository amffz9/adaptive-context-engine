//! Help text: the full text, and per-command views of its "Commands:" entries.

/// The full help text, without a trailing newline.
const HELP: &str = r#"ace — Adaptive Context Engine

Efficient codebase retrieval for AI coding agents.
Uses tree-sitter AST parsing to serve code at multiple detail levels.

Commands:
  ace inspect <file> [more files...] [--level L0|L1|L2|L3] [--symbols a,b | --symbol a --symbol b] [--kinds class,method,property]
      Read a file at the specified detail level (default: L1 signatures). Several files print
      in the order given, each with the same flags, separated by "---" lines; a file that
      fails prints "<path>: <error>" and the others still print (exit 0 unless none could be
      shown). Output stops at about 8,000 tokens; a closing line names the files left out.
      "-" reads the paths from stdin, one per line; a ":<line>" suffix is cut, and indented
      lines and "(...)" notes are skipped, so locate, search and grep output pipe in:
      ace locate auth --quiet | ace inspect - --level L0

  ace locate <path-fragment> [--max N] [--exact] [--from path]
      Find indexed files by relative path, basename, or path segment.

  ace search <query> [--max N] [--kinds class,method,property] [--exact] [--all] [--from path] [--in path]
      Search for symbols by name, docs, signature, and path. When a symbol's name equals the
      query (case-insensitive, or its last qualified segment does), only those and results
      scoring within 50 of the best are returned; stats.trimmed counts the rest and --all
      returns the full list. --in (repeatable) keeps only results under a path or matching a
      glob (`crates/core`, `tests`, `*.rs`, `src/**/net`).

  ace refs <symbol> [more symbols...] [--exact] [--all] [--from path] [--in path]
      Find name-based candidate definitions, exports, imports, in-body usages, and member
      accesses (obj.method()), each with its source line, grouped by file. Several symbols
      give one section each, and a name with no references says so. Owner::name (or Owner.name)
      keeps the definitions inside Owner and the references written Owner::name or called on
      self inside Owner, and counts the rest. Bindings are not
      resolved; --exact matches names case-insensitively, including a qualified name's last
      segment. When some name equals the symbol, names that only contain it are hidden
      (stats.trimmed counts them); --all keeps them.

  ace grep <text> [--regex] [--ignore-case] [-C N | -A N | -B N] [--count | --compact] [--max N] [--from path] [--in path]
      Find lines of the indexed files that contain the text (or match --regex), each with its
      enclosing symbol and that symbol's line range. --max (default 50) caps the matching lines
      shown. -C/--context N adds N lines around each match (-A/--after-context after,
      -B/--before-context before; at most 10), printed as "N- text". -i is --ignore-case.
      --compact leaves out the enclosing definitions (the matches stay under their file);
      --count (-c) prints only "<file>:<count>" per file (--max caps the files listed).

  ace mcp [--root path]
      Serve search, refs, grep, inspect, query, locate, embed and reindex as Model Context
      Protocol tools on stdio (newline-delimited JSON-RPC), for agents that take MCP servers.
      It keeps each index open while it runs; commands that delete an index refuse meanwhile.

  ace daemon status [--json]
      Show the daemons of this user: build, pid, carriers, settings, jobs, served counts, why
      the last one exited, the commands that ran without one (misses), failed starts and the
      next attempt, and what was blocked. The daemon is opt-in: with it on (ACE_DAEMON=1, or
      "daemon": true in .ace.json) every command and "ace mcp" go to it, and run without it,
      with the same output, when it cannot answer. On Linux and macOS, and on Windows when ace
      is built with Rust 1.101 or newer, a command that finds none starts one (its output goes
      to daemon.log in the daemon directory); otherwise "ace daemon run" runs one in the
      foreground.
  ace daemon stop [--now]
      Stop the daemons and wait for them to exit; a bulk embed or reindex is finished first
      unless --now discards it.
  ace daemon jobs [--all] [--json]
      List the jobs a daemon runs: id, state, progress, clients, command (--all: of every
      repository).
  ace daemon cancel <id> | --all
      Cancel a running job, or every job.

  ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--device name] [--explain]
      Find likely files and symbols from a natural-language query.
      Hybrid (lexical + embedding) ranking is used automatically once "ace embed" has run;
      --no-embed forces lexical-only, --embed-only uses dense vectors only, --exact is lexical.

  ace embed [--model name] [--device name] [--dtype q8|fp16|fp32] [--batch-size N|auto] [--write-batch-size N] [--force] [--profile] [--quiet]
      Compute embeddings for every indexed symbol (incremental; --force recomputes all).
      Model precedence: --model, then "embedModel" in .ace.json, then ACE_EMBED_MODEL.
      Device precedence: --device, then "embedDevice" in .ace.json, then ACE_EMBED_DEVICE.
      Dtype precedence: --dtype, then "embedDtype" in .ace.json, then ACE_EMBED_DTYPE.
      Batch "auto" benchmarks 1, 64, 128, and 256; --profile prints phase timings.

  ace benchmark [--device name]... [--dtype name]... [--batch-size N]... [--sample-size N]
      Benchmark embedding backends, precisions, and batch sizes without changing stored vectors.

  ace ls [dir] [--tree]
      List indexed files and their symbols in a directory.
      Use --tree for a recursive view of all subdirectories.

  ace stats
      Show codebase statistics and token savings.

  ace cache list [--json]
      List cached indexes, sizes, last use, and root existence.
  ace cache prune [--older-than <N>d]
      Remove indexes unused for 30 days (default) and missing roots.
  ace cache clear [--root <path> | --all]
      Remove the current root's cached index, or every cached index.
      prune and clear delete nothing while "ace mcp" or a daemon has one of the indexes open.

  ace setup [--agent codex|claude] [--project] [--check | --apply | --rollback]
      Preview agent skill and cache permissions. Use --apply to write, --project for instructions.

  ace uninit [--root <path>] [--force]
      Remove the current root's index: its cache directory, or <root>/.ace/ in repo-local mode.
      Deletes nothing while "ace mcp" or a daemon has the index open. Run inside one, it
      closes the index first; --force cancels an embed or reindex running there instead of
      refusing.

  ace reindex
      Force a full reindex and save cache.

Options:
  --json         Render a machine-readable envelope on stdout
  --quiet        Suppress indexing logs on stderr
  --root <path>  Project root directory (overrides ACE_ROOT and git auto-detection)
  --no-daemon    Run this command without the daemon

Flag syntax:
  Value flags (e.g. --max, --level, --root, --from, --kinds, --kind, --symbols, --symbol,
  --model, --device, --dtype, --batch-size, --write-batch-size, --sample-size, --older-than)
  require a value: either "--flag value" or "--flag=value".
  Boolean flags (e.g. --json, --quiet, --exact, --tree, --explain, --symbols-only,
  --files-only, --no-embed, --embed-only, --force, --profile, --all, --count, --compact) never consume the next argument as a
  value; use "--flag=false" to disable one that defaults on. Unknown flags are an error.

Environment:
  ACE_INDEX_DIR    Override the index cache base directory
  ACE_ROOT         Project root directory (used when --root is not set)
  ACE_EMBED_MODEL  Default embedding model for "ace embed"
  ACE_EMBED_DEVICE Default inference device (auto, cpu, gpu, webgpu, cuda, dml, coreml)
  ACE_EMBED_DTYPE  Default model precision (q8, fp16, fp32)
  ACE_EMBED_BATCH_SIZE        Inference batch size or "auto" (default 16)
  ACE_EMBED_WRITE_BATCH_SIZE  SQLite write batch size (default 4096)
  ACE_MODEL_CACHE  Where downloaded models are stored (default ~/.cache/ace/models)
  ACE_DAEMON_DIR   Where daemons keep their socket, lock and status (default ~/.cache/ace/daemon)
  ACE_DAEMON       1 sends commands to the daemon, 0 does not (default off; before .ace.json)
  ACE_NO_DAEMON    1 runs every command without the daemon (before ACE_DAEMON)
  ACE_DAEMON_TRACE 1 ends stderr with how the daemon answered the command and how long it took
  ACE_DAEMON_IDLE_MS, ACE_DAEMON_GPU_IDLE_MS, ACE_DAEMON_REPO_IDLE_MS, ACE_DAEMON_CACHE_MB,
  ACE_DAEMON_START_WAIT_MS, ACE_DAEMON_SILENCE_MS  Daemon idle time (ms; with a GPU model
                   loaded; before a repository is closed), memory cap (MB), start wait and
                   silence limit; see the README ("Daemon")

Exit codes: 0 ok, 1 internal or index in use, 2 usage, 3 not found, 4 no exact match, 5 embeddings unavailable.

Indexes live in $XDG_CACHE_HOME/ace/indexes/<root-hash>/ace.db (default
~/.cache/ace/indexes).
ACE_INDEX_DIR overrides the base directory. Otherwise "indexDir": "." in
.ace.json keeps the index in <root>/.ace/ace.db.
Relative paths are resolved from the project root. Only changed files are re-parsed."#;

/// The help text, optionally for one command.
///
/// `None` (or a command with no entry) gives the full text. With a command, the output is that
/// command's entries from the "Commands:" section followed by the "Options:" section.
pub fn help_text(command: Option<&str>) -> String {
    let Some(command) = command else {
        return HELP.to_string();
    };
    let blocks = command_blocks(command);
    if blocks.is_empty() {
        return HELP.to_string();
    }
    let mut out = String::new();
    out.push_str("ace ");
    out.push_str(command);
    out.push_str("\n\n");
    for line in &blocks {
        out.push_str(line.strip_prefix("  ").unwrap_or(line));
        out.push('\n');
    }
    out.push('\n');
    out.push_str(&options_section());
    out
}

/// The lines of every entry in "Commands:" whose second word is `command` (entries are a line
/// starting with two spaces and `ace`, plus the lines indented by six spaces that follow).
fn command_blocks(command: &str) -> Vec<&'static str> {
    let mut collected = Vec::new();
    let mut in_commands = false;
    let mut in_block = false;
    for line in HELP.lines() {
        if line == "Commands:" {
            in_commands = true;
            continue;
        }
        if !in_commands {
            continue;
        }
        if line == "Options:" {
            break;
        }
        if let Some(rest) = line.strip_prefix("  ace ") {
            in_block = rest.split_whitespace().next() == Some(command);
            if in_block {
                collected.push(line);
            }
        } else if in_block && line.starts_with("      ") {
            collected.push(line);
        } else {
            in_block = false;
        }
    }
    collected
}

/// The synopsis lines of `command`'s entries (`ace grep <text> [--regex] ...`), for usage errors.
pub fn usage_lines(command: &str) -> Vec<&'static str> {
    command_blocks(command)
        .into_iter()
        .filter_map(|line| {
            line.strip_prefix("  ")
                .filter(|rest| rest.starts_with("ace "))
        })
        .collect()
}

/// The "Options:" section of the full text, up to the blank line that ends it.
fn options_section() -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in HELP.lines() {
        if line == "Options:" {
            inside = true;
        } else if inside && line.is_empty() {
            break;
        }
        if inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_text_matches_the_capture_with_the_registered_correction() {
        let captured = include_str!("../tests/fixtures/help.txt");
        // The fixture may be checked out with CRLF on Windows.
        assert_eq!(
            format!("{}\n", help_text(None)),
            captured.replace("\r\n", "\n")
        );
    }

    #[test]
    fn command_help_has_the_entry_and_the_options() {
        let text = help_text(Some("search"));
        assert!(text.starts_with("ace search\n\nace search <query> [--max N]"));
        assert!(text.contains(
            "\n    Search for symbols by name, docs, signature, and path. When a symbol's name equals the\n"
        ));
        assert!(text.contains("[--exact] [--all] [--from path]"));
        assert!(text.contains("\nOptions:\n  --json "));
        assert!(!text.contains("ace locate"));
    }

    #[test]
    fn grouped_entries_are_all_included() {
        let text = help_text(Some("cache"));
        assert!(text.contains("ace cache list [--json]"));
        assert!(text.contains("ace cache prune"));
        assert!(text.contains("ace cache clear"));
    }

    #[test]
    fn a_command_without_an_entry_gets_the_full_text() {
        assert_eq!(help_text(Some("nope")), help_text(None));
    }
}
