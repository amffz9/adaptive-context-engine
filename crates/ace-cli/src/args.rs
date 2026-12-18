//! Hand-written argument parser.
//!
//! The grammar scans left to right: the first non-`--` token is the command, boolean flags never
//! consume a value, and `--key=value` splits at the first `=`. Each command also accepts
//! `--help`, and only its own flags and positional counts.

use ace_core::request::{
    BenchmarkRequest, CacheRequest, Command, EmbedRequest, GlobalOptions, GrepRequest,
    InspectRequest, LsRequest, QueryRequest, QueryTextRequest, RefsRequest, Request, UninitRequest,
};
use ace_core::text::{js_lower, js_trim};

use crate::help::{help_text, usage_lines};

/// A usage error from parsing; becomes an envelope with command `help`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
}

impl ParseError {
    fn new(message: impl Into<String>) -> Self {
        ParseError {
            message: message.into(),
        }
    }
}

const BOOLEAN_FLAGS: [&str; 18] = [
    "json",
    "quiet",
    "exact",
    "tree",
    "explain",
    "symbols-only",
    "files-only",
    "no-embed",
    "embed-only",
    "force",
    "all",
    "no-daemon",
    "foreground",
    "profile",
    "regex",
    "ignore-case",
    "count",
    "compact",
];

const VALUE_FLAGS: [&str; 19] = [
    "max",
    "in",
    "level",
    "root",
    "from",
    "kinds",
    "kind",
    "symbols",
    "symbol",
    "model",
    "older-than",
    "device",
    "dtype",
    "batch-size",
    "write-batch-size",
    "sample-size",
    "context",
    "before-context",
    "after-context",
];

/// Flags every command accepts (`no-daemon` is read by [`no_daemon`]; `foreground` is accepted
/// and ignored).
const GLOBAL_FLAGS: [&str; 5] = ["json", "quiet", "root", "no-daemon", "foreground"];

/// The result of the left-to-right scan, before any command is interpreted.
struct Scanned {
    command: Option<String>,
    positional: Vec<String>,
    /// Where in `argv` each positional came from.
    positional_at: Vec<usize>,
    /// Every flag in order of appearance (boolean flags carry `"true"` or their inline value).
    flags: Vec<(String, String)>,
    /// `--help` seen after the command (before it, it sets the command to `help`).
    help_after_command: bool,
}

impl Scanned {
    fn values(&self, key: &str) -> impl Iterator<Item = &str> {
        self.flags
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn last(&self, key: &str) -> Option<&str> {
        self.values(key).last()
    }

    /// `hasFlag`: true unless the last value is absent or exactly `"false"`.
    fn has(&self, key: &str) -> bool {
        self.last(key).is_some_and(|value| value != "false")
    }

    /// The last value, with an empty string counted as absent (JavaScript falsiness).
    fn last_non_empty(&self, key: &str) -> Option<String> {
        self.last(key)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }
}

fn scan(argv: &[String]) -> Result<Scanned, ParseError> {
    let mut scanned = Scanned {
        command: None,
        positional: Vec::new(),
        positional_at: Vec::new(),
        flags: Vec::new(),
        help_after_command: false,
    };
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        index += 1;
        let Some(body) = arg.strip_prefix("--") else {
            let is_grep = scanned.command.as_deref().and_then(canonical_command) == Some("grep");
            if let Some((key, inline)) = is_grep.then(|| grep_short_flag(arg)).flatten() {
                if matches!(key, "ignore-case" | "count") {
                    scanned.flags.push((key.to_string(), "true".to_string()));
                    continue;
                }
                let value = match inline {
                    Some(value) => value.to_string(),
                    None => match argv.get(index) {
                        Some(next) if !next.starts_with("--") => {
                            index += 1;
                            next.clone()
                        }
                        _ => return Err(ParseError::new(format!("Missing value for {arg}"))),
                    },
                };
                scanned.flags.push((key.to_string(), value));
                continue;
            }
            if scanned.command.is_none() {
                scanned.command = Some(arg.clone());
            } else {
                scanned.positional.push(arg.clone());
                scanned.positional_at.push(index - 1);
            }
            continue;
        };
        let (key, inline) = match body.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (body, None),
        };
        if key == "help" {
            if scanned.command.is_none() {
                scanned.command = Some("help".to_string());
            } else {
                scanned.help_after_command = true;
            }
            continue;
        }
        if BOOLEAN_FLAGS.contains(&key) {
            scanned
                .flags
                .push((key.to_string(), inline.unwrap_or("true").to_string()));
            continue;
        }
        if VALUE_FLAGS.contains(&key) {
            if let Some(value) = inline {
                scanned.flags.push((key.to_string(), value.to_string()));
            } else {
                match argv.get(index) {
                    Some(next) if !next.starts_with("--") => {
                        scanned.flags.push((key.to_string(), next.clone()));
                        index += 1;
                    }
                    _ => return Err(ParseError::new(format!("Missing value for --{key}"))),
                }
            }
            continue;
        }
        let message = format!("Unknown flag: --{key}");
        return Err(
            match scanned.command.as_deref().and_then(canonical_command) {
                Some(canonical) => command_error(canonical, &format!("--{key}"), message),
                None => ParseError::new(message),
            },
        );
    }
    Ok(scanned)
}

/// The short ripgrep flags `ace grep` also takes: `-i`, `-c`, and `-C`, `-A`, `-B` with a count
/// given as the next argument or attached (`-C3`). Returns the long flag and an attached value.
fn grep_short_flag(arg: &str) -> Option<(&'static str, Option<&str>)> {
    match arg {
        "-i" => return Some(("ignore-case", None)),
        "-c" => return Some(("count", None)),
        _ => {}
    }
    let key = match arg.get(..2)? {
        "-C" => "context",
        "-A" => "after-context",
        "-B" => "before-context",
        _ => return None,
    };
    let rest = &arg[2..];
    if rest.is_empty() {
        Some((key, None))
    } else if rest.bytes().all(|byte| byte.is_ascii_digit()) {
        Some((key, Some(rest)))
    } else {
        None
    }
}

/// What to use instead of a flag `ace <command>` does not take, for flags agents carry over from
/// grep, ripgrep and other tools.
fn flag_hint(command: &str, flag: &str) -> Option<&'static str> {
    let grep = command == "grep";
    Some(match flag {
        "-n" | "--line-number" if grep => "line numbers are always shown",
        "-w" | "--word-regexp" if grep => r"use --regex with \bword\b",
        "-E" | "-P" | "-e" | "--regexp" | "--extended-regexp" | "--perl-regexp" if grep => {
            "use --regex"
        }
        "-F" | "--fixed-strings" if grep => "text is matched literally unless --regex is given",
        "-r" | "-R" | "--recursive" if grep => "grep always searches every indexed file",
        "-g" | "--glob" | "--include" | "-t" | "--type" if grep => {
            "use --in <path|glob>, e.g. --in '*.rs' or --in src/net"
        }
        "-m" | "--max-count" if grep => "use --max N (it counts matching lines)",
        "-l" | "--files-with-matches" if grep => "use --count for one line per file",
        "--context" | "--before-context" | "--after-context" | "-C" | "-A" | "-B" => {
            "context lines are an ace grep option; ace inspect <file> --level L2 --symbol <name> reads a whole body"
        }
        "--limit" | "-n" => "use --max N where the command takes it",
        _ => return None,
    })
}

/// A usage error for `ace <command>`: `message`, a hint for `flag` when there is one, and the
/// command's synopsis from the help text.
fn command_error(command: &str, flag: &str, message: String) -> ParseError {
    let mut text = message;
    if let Some(hint) = flag_hint(command, flag) {
        text.push_str(&format!(" ({hint})"));
    }
    for line in usage_lines(command) {
        text.push_str(&format!("\nUsage: {line}"));
    }
    ParseError::new(text)
}

/// Whether a positional looks like a short flag (`-w`, `-n`), not a value such as `-5`.
fn looks_like_short_flag(arg: &str) -> bool {
    let mut chars = arg.chars();
    chars.next() == Some('-') && chars.next().is_some_and(|c| c.is_ascii_alphabetic())
}

/// The flags a command accepts besides the global ones.
fn command_flags(command: &str) -> &'static [&'static str] {
    match command {
        "inspect" => &["level", "symbol", "symbols", "kinds", "kind"],
        "locate" => &["max", "exact", "from"],
        "search" => &["max", "kinds", "kind", "exact", "all", "from"],
        "grep" => &[
            "regex",
            "ignore-case",
            "count",
            "compact",
            "max",
            "from",
            "context",
            "before-context",
            "after-context",
        ],
        "refs" => &["exact", "all", "from"],
        "query" => &[
            "max",
            "kinds",
            "kind",
            "exact",
            "from",
            "symbols-only",
            "files-only",
            "no-embed",
            "embed-only",
            "explain",
            "device",
        ],
        "ls" => &["tree"],
        "cache" => &["all", "older-than"],
        "uninit" => &["force"],
        "embed" => &[
            "model",
            "force",
            "device",
            "dtype",
            "batch-size",
            "write-batch-size",
            "profile",
        ],
        "benchmark" => &["model", "device", "dtype", "batch-size", "sample-size"],
        _ => &[],
    }
}

/// How many positionals a command takes. `cache` and `embed` take any number: the command itself
/// reports a wrong count with the usage text (envelope command `cache` or `embed`).
fn max_positionals(command: &str) -> usize {
    match command {
        "stats" | "reindex" | "uninit" => 0,
        "cache" | "embed" | "benchmark" => usize::MAX,
        // Several names (or files) in one call.
        "refs" | "inspect" => usize::MAX,
        _ => 1,
    }
}

/// The canonical command for a name or alias, if this build has it.
fn canonical_command(name: &str) -> Option<&'static str> {
    match name {
        "inspect" | "i" => Some("inspect"),
        "locate" | "f" => Some("locate"),
        "search" | "s" => Some("search"),
        "refs" | "r" => Some("refs"),
        "grep" | "g" => Some("grep"),
        "query" | "q" => Some("query"),
        "ls" | "l" => Some("ls"),
        "stats" => Some("stats"),
        "reindex" => Some("reindex"),
        "cache" => Some("cache"),
        "uninit" => Some("uninit"),
        "embed" => Some("embed"),
        "benchmark" => Some("benchmark"),
        _ => None,
    }
}

fn unknown_command(name: &str) -> ParseError {
    ParseError::new(format!("Unknown command: {name}\n\n{}", help_text(None)))
}

/// A positional counted as absent when it is the empty string.
fn first_positional(scanned: &Scanned) -> Option<String> {
    scanned
        .positional
        .first()
        .filter(|value| !value.is_empty())
        .cloned()
}

/// The file path a line of `ace inspect -`'s stdin names: the line trimmed, cut before a
/// `:<line>` suffix (`a.rs:12  fn f()` as `search` prints it), or `None` for an empty line, an
/// indented one (a match or definition under `grep`'s file lines) or one in parentheses (a
/// closing note such as `(3 more; ...)`). A path that starts with `-` gets `./` so it is not read
/// as a flag.
fn stdin_path(line: &str) -> Option<String> {
    if line.starts_with([' ', '\t']) {
        return None;
    }
    let line = js_trim(line);
    if line.is_empty() || (line.starts_with('(') && line.ends_with(')')) {
        return None;
    }
    let bytes = line.as_bytes();
    let cut = bytes.iter().enumerate().find_map(|(at, byte)| {
        if *byte != b':' {
            return None;
        }
        let digits = bytes[at + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let after = bytes.get(at + 1 + digits);
        (digits > 0 && after.is_none_or(|b| b.is_ascii_whitespace() || *b == b':')).then_some(at)
    });
    let path = js_trim(&line[..cut.unwrap_or(line.len())]);
    if path.is_empty() {
        return None;
    }
    Some(if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_string()
    })
}

/// `ace inspect -`: `argv` with its first `-` file replaced by the paths `read` returns (stdin,
/// one per line, see [`stdin_path`]) and any later `-` dropped. Any other command line comes
/// back unchanged and `read` is not called. An error when stdin names no path and no other file
/// is given, or when it cannot be read.
pub fn expand_stdin(
    argv: &[String],
    read: impl FnOnce() -> std::io::Result<String>,
) -> Result<Vec<String>, ParseError> {
    let Ok(scanned) = scan(argv) else {
        return Ok(argv.to_vec());
    };
    let is_inspect = scanned.command.as_deref().and_then(canonical_command) == Some("inspect");
    let dashes: Vec<usize> = scanned
        .positional
        .iter()
        .zip(&scanned.positional_at)
        .filter(|(value, _)| value.as_str() == "-")
        .map(|(_, at)| *at)
        .collect();
    let Some(&first) = dashes
        .first()
        .filter(|_| is_inspect && !scanned.help_after_command)
    else {
        return Ok(argv.to_vec());
    };
    let text = read()
        .map_err(|error| ParseError::new(format!("Cannot read file paths from stdin: {error}")))?;
    let paths: Vec<String> = text.lines().filter_map(stdin_path).collect();
    if paths.is_empty() && scanned.positional.len() == dashes.len() {
        return Err(ParseError::new(
            "No file paths on stdin for \"ace inspect -\" (one path per line).",
        ));
    }
    let mut expanded = Vec::with_capacity(argv.len() + paths.len());
    for (at, arg) in argv.iter().enumerate() {
        if at == first {
            expanded.extend(paths.iter().cloned());
        } else if !dashes.contains(&at) {
            expanded.push(arg.clone());
        }
    }
    Ok(expanded)
}

/// Whether `argv` carries `--no-daemon` (any command takes it): the command runs one-shot.
pub fn no_daemon(argv: &[String]) -> bool {
    scan(argv).is_ok_and(|scanned| scanned.has("no-daemon"))
}

/// Parses `argv` without the program name.
#[expect(
    clippy::too_many_lines,
    reason = "written before the 100-line limit reached this branch; split it when it is next changed"
)]
pub fn parse_args(argv: &[String]) -> Result<Request, ParseError> {
    let scanned = scan(argv)?;
    let global = GlobalOptions {
        json: scanned.has("json"),
        quiet: scanned.has("quiet"),
        root: scanned.last_non_empty("root"),
    };
    let help = |command: Option<&str>| Request {
        global: global.clone(),
        command: Command::Help {
            command: command.map(str::to_string),
        },
    };

    let name = scanned.command.as_deref().unwrap_or("help");
    if name == "help" || name == "-h" {
        return Ok(help(None));
    }

    let is_debug =
        name == "debug" && scanned.positional.first().map(String::as_str) == Some("dump-index");
    let canonical = if is_debug {
        "debug"
    } else {
        canonical_command(name).ok_or_else(|| unknown_command(name))?
    };
    if scanned.help_after_command {
        return Ok(help(Some(canonical)));
    }

    let accepted = command_flags(canonical);
    // `--in` filters search, refs and grep results by path.
    let takes_in = matches!(canonical, "search" | "refs" | "grep");
    for (key, _) in &scanned.flags {
        let key = key.as_str();
        if !GLOBAL_FLAGS.contains(&key) && !accepted.contains(&key) && !(takes_in && key == "in") {
            return Err(command_error(
                canonical,
                &format!("--{key}"),
                format!("Flag --{key} is not valid for \"ace {canonical}\""),
            ));
        }
    }
    let extra = scanned.positional.get(max_positionals(canonical));
    // `ace grep -w foo` reads `-w` as the text: report the flag, not `foo`. `refs` and `inspect`
    // take any number of names or files, and none starts with `-` and a letter, so
    // `ace refs x -C 3` is reported too.
    if (extra.is_some() || matches!(canonical, "refs" | "inspect"))
        && let Some(flag) = scanned
            .positional
            .iter()
            .find(|arg| looks_like_short_flag(arg))
    {
        return Err(command_error(
            canonical,
            flag,
            format!("Unknown flag for \"ace {canonical}\": {flag}"),
        ));
    }
    if let Some(extra) = extra {
        return Err(command_error(
            canonical,
            extra,
            format!("Unexpected argument for \"ace {canonical}\": {extra}"),
        ));
    }

    let command = match canonical {
        "inspect" => Command::Inspect(InspectRequest {
            file: first_positional(&scanned),
            more: scanned.positional.iter().skip(1).cloned().collect(),
            level: scanned.last_non_empty("level"),
            symbols: collect_symbols(&scanned),
            kinds: collect_kinds(&scanned),
        }),
        "locate" => Command::Locate(query_request(&scanned)),
        "search" => Command::Search(query_request(&scanned)),
        "refs" => Command::Refs(RefsRequest {
            symbol: first_positional(&scanned),
            exact: scanned.has("exact"),
            from: scanned.last_non_empty("from"),
            all: scanned.has("all"),
            within: within(&scanned),
            more: scanned.positional.iter().skip(1).cloned().collect(),
        }),
        "grep" => Command::Grep(GrepRequest {
            pattern: first_positional(&scanned),
            regex: scanned.has("regex"),
            ignore_case: scanned.has("ignore-case"),
            max: scanned.last_non_empty("max"),
            from: scanned.last_non_empty("from"),
            within: within(&scanned),
            context: scanned.last("context").map(str::to_string),
            before: scanned.last("before-context").map(str::to_string),
            after: scanned.last("after-context").map(str::to_string),
            count: scanned.has("count"),
            compact: scanned.has("compact"),
        }),
        "query" => Command::Query(QueryTextRequest {
            query: first_positional(&scanned),
            exact: scanned.has("exact"),
            symbols_only: scanned.has("symbols-only"),
            files_only: scanned.has("files-only"),
            no_embed: scanned.has("no-embed"),
            embed_only: scanned.has("embed-only"),
            explain: scanned.has("explain"),
            from: scanned.last_non_empty("from"),
            kinds: collect_kinds(&scanned),
            // `--max=` stays `Some("")`; the command rejects it.
            max: scanned.last("max").map(str::to_string),
            device: scanned.last("device").map(str::to_string),
        }),
        "ls" => Command::Ls(LsRequest {
            dir: first_positional(&scanned),
            tree: scanned.has("tree"),
        }),
        "stats" => Command::Stats,
        "reindex" => Command::Reindex,
        "cache" => Command::Cache(CacheRequest {
            positionals: scanned.positional.clone(),
            all: scanned.has("all"),
            // `--older-than=` stays `Some("")`: the command rejects it.
            older_than: scanned.last("older-than").map(str::to_string),
            root: global.root.clone(),
        }),
        "uninit" => Command::Uninit(UninitRequest {
            root: global.root.clone(),
            force: scanned.has("force"),
        }),
        "embed" => Command::Embed(EmbedRequest {
            positionals: scanned.positional.clone(),
            // `--model=` stays `Some("")`: the command treats an empty `--model` as given (it
            // skips `.ace.json`) and resolves it to the default.
            model: scanned.last("model").map(str::to_string),
            force: scanned.has("force"),
            device: scanned.last("device").map(str::to_string),
            dtype: scanned.last("dtype").map(str::to_string),
            batch_size: scanned.last("batch-size").map(str::to_string),
            write_batch_size: scanned.last("write-batch-size").map(str::to_string),
            profile: scanned.has("profile"),
        }),
        "benchmark" => Command::Benchmark(BenchmarkRequest {
            positionals: scanned.positional.clone(),
            model: scanned.last("model").map(str::to_string),
            devices: scanned.values("device").map(str::to_string).collect(),
            dtypes: scanned.values("dtype").map(str::to_string).collect(),
            batch_sizes: scanned.values("batch-size").map(str::to_string).collect(),
            sample_size: scanned.last("sample-size").map(str::to_string),
        }),
        _ => Command::DumpIndex,
    };
    Ok(Request { global, command })
}

/// `--in` values, empty ones dropped.
fn within(scanned: &Scanned) -> Vec<String> {
    scanned
        .values("in")
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .collect()
}

fn query_request(scanned: &Scanned) -> QueryRequest {
    QueryRequest {
        within: within(scanned),
        query: first_positional(scanned),
        exact: scanned.has("exact"),
        all: scanned.has("all"),
        from: scanned.last_non_empty("from"),
        kinds: collect_kinds(scanned),
        // An empty `--max=` is passed on so the command can reject it.
        max: scanned.last("max").map(str::to_string),
    }
}

/// Every `--symbols` entry split on commas, then every `--symbol`, trimmed, empties dropped.
fn collect_symbols(scanned: &Scanned) -> Vec<String> {
    let listed = scanned.values("symbols").flat_map(|value| value.split(','));
    let single = scanned.values("symbol");
    listed
        .chain(single)
        .map(|symbol| js_trim(symbol).to_string())
        .filter(|symbol| !symbol.is_empty())
        .collect()
}

/// Every `--kinds` value, then every `--kind` value, each split on `,`, trimmed and lower-cased,
/// empties dropped.
fn collect_kinds(scanned: &Scanned) -> Vec<String> {
    let split = scanned
        .values("kinds")
        .flat_map(|value| value.split(','))
        .map(|part| js_lower(js_trim(part)));
    let single = scanned
        .values("kind")
        .flat_map(|value| value.split(','))
        .map(|part| js_lower(js_trim(part)));
    split
        .chain(single)
        .filter(|name| !name.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn parse(parts: &[&str]) -> Result<Request, ParseError> {
        parse_args(&argv(parts))
    }

    fn command(parts: &[&str]) -> Command {
        parse(parts).expect("parses").command
    }

    fn global(parts: &[&str]) -> GlobalOptions {
        parse(parts).expect("parses").global
    }

    fn error(parts: &[&str]) -> String {
        parse(parts).expect_err("fails").message
    }

    /// The first line of a usage error (later lines carry the command's synopsis).
    fn error_line(parts: &[&str]) -> String {
        error(parts).lines().next().unwrap_or_default().to_string()
    }

    #[test]
    fn no_command_means_help() {
        assert_eq!(command(&[]), Command::Help { command: None });
        assert_eq!(command(&["--help"]), Command::Help { command: None });
        assert_eq!(command(&["-h"]), Command::Help { command: None });
        assert_eq!(command(&["help"]), Command::Help { command: None });
        assert_eq!(command(&["--json"]), Command::Help { command: None });
        assert!(global(&["--json"]).json);
    }

    #[test]
    fn help_after_a_command_is_per_command_help() {
        assert_eq!(
            command(&["search", "--help"]),
            Command::Help {
                command: Some("search".into())
            }
        );
        assert_eq!(
            command(&["s", "x", "--help"]),
            Command::Help {
                command: Some("search".into())
            }
        );
        assert_eq!(
            command(&["help", "--help"]),
            Command::Help { command: None }
        );
    }

    #[test]
    fn aliases_resolve() {
        for (alias, expect) in [
            ("i", "inspect"),
            ("f", "locate"),
            ("s", "search"),
            ("r", "refs"),
            ("l", "ls"),
            ("q", "query"),
        ] {
            let parsed = command(&[alias, "x"]);
            let name = match parsed {
                Command::Inspect(_) => "inspect",
                Command::Locate(_) => "locate",
                Command::Search(_) => "search",
                Command::Refs(_) => "refs",
                Command::Ls(_) => "ls",
                Command::Query(_) => "query",
                other => panic!("{other:?}"),
            };
            assert_eq!(name, expect);
        }
        assert_eq!(command(&["stats"]), Command::Stats);
    }

    #[test]
    fn missing_values_are_usage_errors() {
        assert_eq!(error(&["inspect", "--level"]), "Missing value for --level");
        assert_eq!(
            error(&["search", "foo", "--kinds"]),
            "Missing value for --kinds"
        );
        assert_eq!(
            error(&["search", "foo", "--kinds", "--json"]),
            "Missing value for --kinds"
        );
        assert_eq!(error(&["grep", "foo", "-C"]), "Missing value for -C");
    }

    fn grep(parts: &[&str]) -> GrepRequest {
        match command(parts) {
            Command::Grep(request) => request,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn grep_takes_ripgrep_short_flags() {
        let request = grep(&["grep", "foo", "-C", "3", "-i"]);
        assert_eq!(request.context.as_deref(), Some("3"));
        assert!(request.ignore_case);
        let request = grep(&["g", "foo", "-A2", "-B", "1"]);
        assert_eq!(request.after.as_deref(), Some("2"));
        assert_eq!(request.before.as_deref(), Some("1"));
        assert_eq!(
            grep(&["grep", "foo", "--context=4"]).context.as_deref(),
            Some("4")
        );
        // Only after the command, and only for grep: elsewhere a dash token stays plain.
        assert_eq!(
            command(&["search", "-C"]),
            Command::Search(QueryRequest {
                query: Some("-C".into()),
                ..QueryRequest::default()
            })
        );
        // `-Cx` is not a count, so it is the text.
        assert_eq!(grep(&["grep", "-Cx"]).pattern.as_deref(), Some("-Cx"));
        let request = grep(&["grep", "foo", "-c"]);
        assert!(request.count && !request.compact);
        let request = grep(&["grep", "foo", "--compact"]);
        assert!(request.compact && !request.count);
        assert!(
            error(&["grep", "foo", "-l"]).starts_with(
                "Unknown flag for \"ace grep\": -l (use --count for one line per file)"
            )
        );
        assert!(
            error(&["search", "foo", "--count"])
                .starts_with("Flag --count is not valid for \"ace search\"")
        );
    }

    #[test]
    fn unknown_flags_name_a_replacement_and_the_usage() {
        let message = error(&["grep", "-w", "foo"]);
        assert_eq!(
            message.lines().next(),
            Some(r#"Unknown flag for "ace grep": -w (use --regex with \bword\b)"#)
        );
        assert!(
            message.contains("\nUsage: ace grep <text> [--regex]"),
            "{message}"
        );
        assert!(
            error(&["grep", "foo", "--glob", "*.rs"])
                .starts_with("Unknown flag: --glob (use --in <path|glob>")
        );
        assert!(error(&["refs", "x", "-C", "3"]).starts_with(
            "Unknown flag for \"ace refs\": -C (context lines are an ace grep option"
        ));
        assert!(
            error(&["search", "x", "--context", "2"])
                .starts_with("Flag --context is not valid for \"ace search\" (context lines")
        );
        // Every synopsis of a grouped entry is listed.
        assert_eq!(
            error(&["cache", "--exact"])
                .lines()
                .filter(|l| l.starts_with("Usage: "))
                .count(),
            3
        );
    }

    #[test]
    fn unknown_flags_are_usage_errors() {
        assert_eq!(
            error_line(&["search", "x", "--bogus"]),
            "Unknown flag: --bogus"
        );
        assert_eq!(error_line(&["search", "x", "--"]), "Unknown flag: --");
        assert_eq!(
            error_line(&["stats", "--help=1", "--nope=2"]),
            "Unknown flag: --nope"
        );
    }

    #[test]
    fn single_dash_tokens_are_plain() {
        assert_eq!(
            command(&["search", "-x"]),
            Command::Search(QueryRequest {
                query: Some("-x".into()),
                ..QueryRequest::default()
            })
        );
        // A negative number is an acceptable value.
        assert_eq!(
            command(&["search", "q", "--max", "-5"]),
            Command::Search(QueryRequest {
                query: Some("q".into()),
                max: Some("-5".into()),
                ..QueryRequest::default()
            })
        );
    }

    #[test]
    fn repeated_symbol_flags_accumulate() {
        assert_eq!(
            command(&["inspect", "f", "--symbol", "a", "--symbol", "b"]),
            Command::Inspect(InspectRequest {
                file: Some("f".into()),
                symbols: vec!["a".into(), "b".into()],
                ..InspectRequest::default()
            })
        );
    }

    #[test]
    fn symbols_split_on_commas_then_symbol_values_trimmed() {
        assert_eq!(
            command(&[
                "inspect",
                "f",
                "--symbol",
                " c ",
                "--symbols",
                "a, b,,",
                "--symbols=d"
            ]),
            Command::Inspect(InspectRequest {
                file: Some("f".into()),
                symbols: vec!["a".into(), "b".into(), "d".into(), "c".into()],
                ..InspectRequest::default()
            })
        );
    }

    #[test]
    fn kinds_split_first_then_single_kinds() {
        assert_eq!(
            command(&[
                "search",
                "q",
                "--kind",
                "method",
                "--kinds",
                "class,function",
                "--kinds=enum"
            ]),
            Command::Search(QueryRequest {
                query: Some("q".into()),
                kinds: vec![
                    "class".into(),
                    "function".into(),
                    "enum".into(),
                    "method".into()
                ],
                ..QueryRequest::default()
            })
        );
    }

    #[test]
    fn kind_values_are_split_on_commas() {
        let argv = ["search", "q", "--kind", "Method, class", "--kinds", "enum"];
        let kinds = match command(&argv) {
            Command::Search(request) => request.kinds,
            other => panic!("not a search: {other:?}"),
        };
        assert_eq!(kinds, ["enum", "method", "class"]);
    }

    /// Search and locate pass an empty `--max=` on, so the command rejects it.
    #[test]
    fn empty_max_reaches_the_command() {
        for name in ["search", "locate"] {
            let argv = [name, "q", "--max", "3", "--max="];
            let max = |command: Command| match command {
                Command::Search(request) | Command::Locate(request) => request.max,
                other => panic!("not a search: {other:?}"),
            };
            assert_eq!(max(command(&argv)), Some(String::new()));
        }
    }

    #[test]
    fn scalar_flags_keep_the_last_value() {
        assert_eq!(
            command(&["inspect", "f", "--level", "L0", "--level=L2"]),
            Command::Inspect(InspectRequest {
                file: Some("f".into()),
                level: Some("L2".into()),
                ..InspectRequest::default()
            })
        );
        assert_eq!(
            global(&["stats", "--root", "a", "--root", "b"]).root,
            Some("b".into())
        );
    }

    #[test]
    fn boolean_flags_never_consume_the_next_token() {
        assert_eq!(
            command(&["search", "--exact", "q"]),
            Command::Search(QueryRequest {
                query: Some("q".into()),
                exact: true,
                ..QueryRequest::default()
            })
        );
        let parsed = parse(&["--json", "stats"]).expect("parses");
        assert!(parsed.global.json);
        assert_eq!(parsed.command, Command::Stats);
    }

    #[test]
    fn boolean_values_follow_has_flag() {
        assert!(!global(&["stats", "--json=false"]).json);
        assert!(global(&["stats", "--json=0"]).json);
        assert!(global(&["stats", "--json="]).json);
        assert!(global(&["stats", "--json=true"]).json);
        assert!(!global(&["stats", "--json", "--json=false"]).json);
        assert!(global(&["stats", "--json=false", "--json"]).json);
        assert_eq!(
            command(&["ls", "src", "--tree=false"]),
            Command::Ls(LsRequest {
                dir: Some("src".into()),
                tree: false
            })
        );
    }

    #[test]
    fn inline_values_split_at_the_first_equals() {
        assert_eq!(
            command(&["search", "q", "--from=a=b"]),
            Command::Search(QueryRequest {
                query: Some("q".into()),
                from: Some("a=b".into()),
                ..QueryRequest::default()
            })
        );
    }

    #[test]
    fn empty_strings_are_falsy() {
        assert_eq!(
            command(&["search", ""]),
            Command::Search(QueryRequest::default())
        );
        assert_eq!(global(&["stats", "--root", ""]).root, None);
        assert_eq!(global(&["stats", "--root="]).root, None);
        assert_eq!(command(&["ls", ""]), Command::Ls(LsRequest::default()));
    }

    #[test]
    fn missing_positionals_are_left_to_the_command() {
        assert_eq!(
            command(&["inspect"]),
            Command::Inspect(InspectRequest::default())
        );
        assert_eq!(command(&["refs"]), Command::Refs(RefsRequest::default()));
    }

    #[test]
    fn unknown_commands_carry_the_help_text() {
        let message = error(&["bogus"]);
        assert!(message.starts_with("Unknown command: bogus\n\nace — Adaptive Context Engine\n"));
        assert!(message.ends_with("Only changed files are re-parsed."));
        assert!(error(&["bogus", "--help"]).starts_with("Unknown command: bogus\n\n"));
    }

    #[test]
    fn flag_scan_errors_come_before_unknown_command() {
        assert_eq!(error_line(&["bogus", "--nope"]), "Unknown flag: --nope");
    }

    #[test]
    fn flags_a_command_does_not_use_are_rejected() {
        assert_eq!(
            error_line(&["stats", "--exact"]),
            "Flag --exact is not valid for \"ace stats\""
        );
        assert_eq!(
            error_line(&["refs", "x", "--max", "3"]),
            "Flag --max is not valid for \"ace refs\""
        );
        assert_eq!(
            error_line(&["locate", "x", "--kinds", "class"]),
            "Flag --kinds is not valid for \"ace locate\""
        );
        assert_eq!(
            error_line(&["ls", "--level", "L1"]),
            "Flag --level is not valid for \"ace ls\""
        );
    }

    #[test]
    fn global_and_ignored_flags_are_accepted_everywhere() {
        for name in [
            "stats", "ls", "refs", "inspect", "search", "locate", "query",
        ] {
            assert!(
                parse(&[
                    name,
                    "--json",
                    "--quiet",
                    "--root",
                    "r",
                    "--no-daemon",
                    "--foreground"
                ])
                .is_ok(),
                "{name}"
            );
        }
        let parsed = parse(&["stats", "--quiet", "--root=/r"]).expect("parses");
        assert!(parsed.global.quiet);
        assert_eq!(parsed.global.root.as_deref(), Some("/r"));
    }

    #[test]
    fn extra_positionals_are_rejected() {
        assert_eq!(
            error_line(&["search", "a", "b"]),
            "Unexpected argument for \"ace search\": b"
        );
        assert_eq!(
            error_line(&["stats", "x"]),
            "Unexpected argument for \"ace stats\": x"
        );
        assert_eq!(
            error_line(&["ls", "a", "b"]),
            "Unexpected argument for \"ace ls\": b"
        );
    }

    #[test]
    fn max_stays_raw_for_the_command_to_validate() {
        assert_eq!(
            command(&["locate", "x", "--max", "abc"]),
            Command::Locate(QueryRequest {
                query: Some("x".into()),
                max: Some("abc".into()),
                ..QueryRequest::default()
            })
        );
    }

    #[test]
    fn query_parses_every_flag() {
        assert_eq!(
            command(&[
                "q",
                "refresh token",
                "--max",
                "3",
                "--max=",
                "--kinds",
                "Class, method",
                "--kind",
                "enum",
                "--exact",
                "--from",
                "src",
                "--symbols-only",
                "--files-only=false",
                "--no-embed",
                "--embed-only=0",
                "--explain"
            ]),
            Command::Query(QueryTextRequest {
                query: Some("refresh token".into()),
                exact: true,
                symbols_only: true,
                files_only: false,
                no_embed: true,
                embed_only: true,
                explain: true,
                from: Some("src".into()),
                kinds: vec!["class".into(), "method".into(), "enum".into()],
                max: Some(String::new()),
                device: None,
            })
        );
        assert_eq!(
            command(&["query", "", "--from="]),
            Command::Query(QueryTextRequest::default())
        );
        assert_eq!(
            command(&["query", "-x"]),
            Command::Query(QueryTextRequest {
                query: Some("-x".into()),
                ..QueryTextRequest::default()
            })
        );
        assert_eq!(
            error_line(&["query", "a", "b"]),
            "Unexpected argument for \"ace query\": b"
        );
        assert_eq!(
            error_line(&["query", "a", "--tree"]),
            "Flag --tree is not valid for \"ace query\""
        );
        assert_eq!(
            command(&["query", "--help"]),
            Command::Help {
                command: Some("query".into())
            }
        );
    }

    #[test]
    fn reindex_takes_no_positionals_or_command_flags() {
        assert_eq!(command(&["reindex"]), Command::Reindex);
        let parsed =
            parse(&["reindex", "--json", "--quiet", "--root=/r", "--no-daemon"]).expect("parses");
        assert_eq!(parsed.command, Command::Reindex);
        assert_eq!(parsed.global.root.as_deref(), Some("/r"));
        assert_eq!(
            error_line(&["reindex", "extra"]),
            "Unexpected argument for \"ace reindex\": extra"
        );
        assert_eq!(
            error_line(&["reindex", "--all"]),
            "Flag --all is not valid for \"ace reindex\""
        );
        assert_eq!(
            command(&["reindex", "--help"]),
            Command::Help {
                command: Some("reindex".into())
            }
        );
    }

    #[test]
    fn cache_keeps_every_positional_and_raw_values() {
        assert_eq!(command(&["cache"]), Command::Cache(CacheRequest::default()));
        assert_eq!(
            command(&[
                "cache",
                "clear",
                "extra",
                "",
                "--all",
                "--older-than=",
                "--root",
                "/r"
            ]),
            Command::Cache(CacheRequest {
                positionals: vec!["clear".into(), "extra".into(), String::new()],
                all: true,
                older_than: Some(String::new()),
                root: Some("/r".into()),
            })
        );
        assert_eq!(
            command(&[
                "cache",
                "prune",
                "--older-than",
                "7d",
                "--all=false",
                "--root="
            ]),
            Command::Cache(CacheRequest {
                positionals: vec!["prune".into()],
                all: false,
                older_than: Some("7d".into()),
                root: None,
            })
        );
        assert_eq!(
            error_line(&["cache", "list", "--exact"]),
            "Flag --exact is not valid for \"ace cache\""
        );
        assert_eq!(
            error(&["cache", "prune", "--older-than"]),
            "Missing value for --older-than"
        );
        assert_eq!(
            command(&["cache", "list", "--help"]),
            Command::Help {
                command: Some("cache".into())
            }
        );
        assert!(error(&["c"]).starts_with("Unknown command: c\n\n"));
    }

    #[test]
    fn embed_and_benchmark_parse_the_gpu_options() {
        assert_eq!(
            command(&[
                "embed",
                "--device",
                "dml",
                "--dtype=fp16",
                "--batch-size",
                "auto",
                "--write-batch-size=512",
                "--profile",
            ]),
            Command::Embed(EmbedRequest {
                device: Some("dml".into()),
                dtype: Some("fp16".into()),
                batch_size: Some("auto".into()),
                write_batch_size: Some("512".into()),
                profile: true,
                ..EmbedRequest::default()
            })
        );
        // Repeated list flags are all kept for `benchmark`; `--device` is also a `query` flag.
        assert_eq!(
            command(&[
                "benchmark",
                "--device",
                "dml,cpu",
                "--device=cuda",
                "--batch-size",
                "32,64",
                "--sample-size",
                "100",
            ]),
            Command::Benchmark(BenchmarkRequest {
                devices: vec!["dml,cpu".into(), "cuda".into()],
                batch_sizes: vec!["32,64".into()],
                sample_size: Some("100".into()),
                ..BenchmarkRequest::default()
            })
        );
        match command(&["query", "x", "--device", "cpu"]) {
            Command::Query(query) => assert_eq!(query.device.as_deref(), Some("cpu")),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            error_line(&["embed", "--sample-size", "3"]),
            "Flag --sample-size is not valid for \"ace embed\""
        );
        assert_eq!(
            error(&["benchmark", "--device"]),
            "Missing value for --device"
        );
    }

    #[test]
    fn embed_parses_model_force_and_any_positionals() {
        assert_eq!(command(&["embed"]), Command::Embed(EmbedRequest::default()));
        assert_eq!(
            command(&["embed", "--model", "a", "--model=b", "--force"]),
            Command::Embed(EmbedRequest {
                positionals: vec![],
                model: Some("b".into()),
                force: true,
                ..EmbedRequest::default()
            })
        );
        // `--model=` is given (it skips `.ace.json`); `--force=false` is off.
        assert_eq!(
            command(&["embed", "--model=", "--force=false"]),
            Command::Embed(EmbedRequest {
                positionals: vec![],
                model: Some(String::new()),
                force: false,
                ..EmbedRequest::default()
            })
        );
        // Positionals reach the command, which prints the usage text.
        assert_eq!(
            command(&["embed", "extra", "more", "--json", "--quiet"]),
            Command::Embed(EmbedRequest {
                positionals: vec!["extra".into(), "more".into()],
                model: None,
                force: false,
                ..EmbedRequest::default()
            })
        );
        assert_eq!(error(&["embed", "--model"]), "Missing value for --model");
        assert_eq!(
            error_line(&["embed", "--exact"]),
            "Flag --exact is not valid for \"ace embed\""
        );
        assert_eq!(
            error_line(&["query", "x", "--model", "m"]),
            "Flag --model is not valid for \"ace query\""
        );
        assert_eq!(
            command(&["embed", "--help"]),
            Command::Help {
                command: Some("embed".into())
            }
        );
        assert!(global(&["embed", "--root", "/p", "--json"]).json);
    }

    #[test]
    fn debug_dump_index_is_a_hidden_request() {
        let parsed = parse(&["debug", "dump-index", "--root", "/r"]).expect("parses");
        assert_eq!(parsed.command, Command::DumpIndex);
        assert_eq!(parsed.global.root.as_deref(), Some("/r"));
        assert!(error(&["debug"]).starts_with("Unknown command: debug"));
        assert!(error(&["debug", "other"]).starts_with("Unknown command: debug"));
        assert!(parse(&["debug", "dump-index", "extra"]).is_err());
    }

    #[test]
    fn inspect_accepts_its_own_flags() {
        assert_eq!(
            command(&[
                "i",
                "a.ts",
                "--level=L2",
                "--kinds",
                "class",
                "--symbol",
                "x"
            ]),
            Command::Inspect(InspectRequest {
                file: Some("a.ts".into()),
                level: Some("L2".into()),
                symbols: vec!["x".into()],
                kinds: vec!["class".into()],
                ..InspectRequest::default()
            })
        );
    }

    #[test]
    fn inspect_takes_several_files_and_rejects_short_flags_among_them() {
        assert_eq!(
            command(&["inspect", "a.ts", "b.ts", "--level", "L0", "c.ts"]),
            Command::Inspect(InspectRequest {
                file: Some("a.ts".into()),
                more: vec!["b.ts".into(), "c.ts".into()],
                level: Some("L0".into()),
                ..InspectRequest::default()
            })
        );
        assert!(
            error(&["inspect", "a.ts", "-x"]).starts_with("Unknown flag for \"ace inspect\": -x")
        );
        assert_eq!(
            command(&["inspect", "-"]),
            Command::Inspect(InspectRequest {
                file: Some("-".into()),
                ..InspectRequest::default()
            })
        );
    }

    fn strings(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    #[test]
    fn stdin_paths_replace_the_dash() {
        let read = |text: &'static str| move || Ok(text.to_string());
        let expanded = expand_stdin(
            &strings(&["inspect", "a.rs", "-", "--level", "L0"]),
            read(
                "b.rs\r\n\nc.rs:12  fn c()\n  12: c()\n(3 more; --max N shows more)\nC:\\x\\d.rs\n-e.rs\n",
            ),
        );
        assert_eq!(
            expanded,
            Ok(strings(&[
                "inspect",
                "a.rs",
                "b.rs",
                "c.rs",
                "C:\\x\\d.rs",
                "./-e.rs",
                "--level",
                "L0"
            ]))
        );
        // Nothing to expand: argv comes back unchanged and stdin is not read.
        let untouched = strings(&["inspect", "a.rs", "--symbol", "-"]);
        assert_eq!(
            expand_stdin(&untouched, || panic!("stdin read")),
            Ok(untouched.clone())
        );
        let grep = strings(&["grep", "-", "--json"]);
        assert_eq!(
            expand_stdin(&grep, || panic!("stdin read")),
            Ok(grep.clone())
        );
        // Empty stdin with no other file is a usage error.
        let empty = expand_stdin(&strings(&["inspect", "-"]), read("\n \n"));
        assert!(empty.is_err_and(|error| error.message.contains("No file paths on stdin")));
        // A second `-` adds nothing.
        assert_eq!(
            expand_stdin(&strings(&["i", "-", "a.rs", "-"]), read("b.rs")),
            Ok(strings(&["i", "b.rs", "a.rs"]))
        );
    }
}
