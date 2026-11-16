//! Hand-written argument parser. Packet P8.
//! Contract: `plans/rust-port/contracts/front-end.md`.
//!
//! The grammar follows `src/arguments.ts` exactly (scan left to right, first non-`--` token is the
//! command, boolean flags never consume a value, `--key=value` splits at the first `=`), then
//! applies the registered deviations: per-command `--help`, strict per-command flags and
//! positional counts.

use ace_core::deviation::{self, Deviation};
use ace_core::request::{
    BenchmarkRequest, CacheRequest, Command, EmbedRequest, GlobalOptions, GrepRequest,
    InspectRequest, LsRequest, QueryRequest, QueryTextRequest, RefsRequest, Request,
};
use ace_core::text::{js_lower, js_trim};

use crate::help::help_text;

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

const BOOLEAN_FLAGS: [&str; 16] = [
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
];

const VALUE_FLAGS: [&str; 16] = [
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
];

/// Flags every command accepts (`no-daemon` and `foreground` are accepted and ignored).
const GLOBAL_FLAGS: [&str; 5] = ["json", "quiet", "root", "no-daemon", "foreground"];

/// The result of the left-to-right scan, before any command is interpreted.
struct Scanned {
    command: Option<String>,
    positional: Vec<String>,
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
        flags: Vec::new(),
        help_after_command: false,
    };
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        index += 1;
        let Some(body) = arg.strip_prefix("--") else {
            if scanned.command.is_none() {
                scanned.command = Some(arg.clone());
            } else {
                scanned.positional.push(arg.clone());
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
        return Err(ParseError::new(format!("Unknown flag: --{key}")));
    }
    Ok(scanned)
}

/// The flags a command accepts besides the global ones.
fn command_flags(command: &str) -> &'static [&'static str] {
    match command {
        "inspect" => &["level", "symbol", "symbols", "kinds", "kind"],
        "locate" => &["max", "exact", "from"],
        "search" if deviation::active(Deviation::S1) => {
            &["max", "kinds", "kind", "exact", "all", "from"]
        }
        "search" => &["max", "kinds", "kind", "exact", "from"],
        "grep" => &["regex", "ignore-case", "max", "from"],
        "refs" if deviation::active(Deviation::R2) => &["exact", "all", "from"],
        "refs" => &["exact", "from"],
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
/// reports a wrong count with the oracle's usage text (envelope command `cache` or `embed`).
fn max_positionals(command: &str) -> usize {
    match command {
        "stats" | "reindex" => 0,
        "cache" | "embed" | "benchmark" => usize::MAX,
        // Deviation `R3`: several names in one call.
        "refs" if deviation::active(Deviation::R3) => usize::MAX,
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
        // Deviation `T1`: the oracle has no `grep`.
        "grep" | "g" if deviation::active(Deviation::T1) => Some("grep"),
        "query" | "q" => Some("query"),
        "ls" | "l" => Some("ls"),
        "stats" => Some("stats"),
        "reindex" => Some("reindex"),
        "cache" => Some("cache"),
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

/// Parses `argv` without the program name.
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
    // Deviation `W1`: `--in` filters search, refs and grep results by path.
    let takes_in =
        deviation::active(Deviation::W1) && matches!(canonical, "search" | "refs" | "grep");
    for (key, _) in &scanned.flags {
        let key = key.as_str();
        if !GLOBAL_FLAGS.contains(&key) && !accepted.contains(&key) && !(takes_in && key == "in") {
            return Err(ParseError::new(format!(
                "Flag --{key} is not valid for \"ace {canonical}\""
            )));
        }
    }
    if let Some(extra) = scanned.positional.get(max_positionals(canonical)) {
        return Err(ParseError::new(format!(
            "Unexpected argument for \"ace {canonical}\": {extra}"
        )));
    }

    let command = match canonical {
        "inspect" => Command::Inspect(InspectRequest {
            file: first_positional(&scanned),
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
            // `--max=` stays `Some("")`: the oracle treats it as explicit (no score cutoff);
            // under `A50` the command rejects it.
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

/// `--in` values, empty ones dropped (deviation `W1`).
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
        max: if deviation::active(Deviation::A50) {
            // `--max=` reaches `parseMax`, which rejects it (fired there).
            scanned.last("max").map(str::to_string)
        } else {
            scanned.last_non_empty("max")
        },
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

/// `parseKindFlags` (`engine.ts:147`): every `--kinds` value split on `,`, then every `--kind` value
/// as is (not split), each trimmed and lower-cased, empties dropped.
///
/// Deviation `A16`: `--kind` values are split on `,` too.
fn collect_kinds(scanned: &Scanned) -> Vec<String> {
    let split = scanned
        .values("kinds")
        .flat_map(|value| value.split(','))
        .map(|part| js_lower(js_trim(part)));
    let single: Vec<String> = if deviation::active(Deviation::A16) {
        scanned
            .values("kind")
            .inspect(|value| {
                if value.contains(',') {
                    deviation::fired(Deviation::A16);
                }
            })
            .flat_map(|value| value.split(','))
            .map(|part| js_lower(js_trim(part)))
            .collect()
    } else {
        scanned
            .values("kind")
            .map(|value| js_lower(js_trim(value)))
            .collect()
    };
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
    }

    #[test]
    fn unknown_flags_are_usage_errors() {
        assert_eq!(error(&["search", "x", "--bogus"]), "Unknown flag: --bogus");
        assert_eq!(error(&["search", "x", "--"]), "Unknown flag: --");
        assert_eq!(
            error(&["stats", "--help=1", "--nope=2"]),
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

    /// Deviation `A16`: `--kind` values are split on `,` (the oracle keeps `a,b` whole).
    #[test]
    fn kind_values_split_under_a16() {
        let argv = ["search", "q", "--kind", "Method, class", "--kinds", "enum"];
        let fixed = deviation::scoped(deviation::ALL & !Deviation::A16.bit(), || command(&argv));
        let oracle = deviation::scoped(deviation::ALL, || command(&argv));
        let kinds = |command: Command| match command {
            Command::Search(request) => request.kinds,
            other => panic!("not a search: {other:?}"),
        };
        assert_eq!(kinds(fixed), ["enum", "method", "class"]);
        assert_eq!(kinds(oracle), ["enum", "method, class"]);
    }

    /// Deviation `A50`: search and locate pass `--max=` on (the command rejects it); the oracle
    /// drops it as absent.
    #[test]
    fn empty_max_reaches_the_command_under_a50() {
        for name in ["search", "locate"] {
            let argv = [name, "q", "--max", "3", "--max="];
            let max = |command: Command| match command {
                Command::Search(request) | Command::Locate(request) => request.max,
                other => panic!("not a search: {other:?}"),
            };
            let fixed =
                deviation::scoped(deviation::ALL & !Deviation::A50.bit(), || command(&argv));
            assert_eq!(max(fixed), Some(String::new()));
            assert_eq!(
                max(deviation::scoped(deviation::ALL, || command(&argv))),
                None
            );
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
        assert_eq!(error(&["bogus", "--nope"]), "Unknown flag: --nope");
    }

    #[test]
    fn flags_a_command_does_not_use_are_rejected() {
        assert_eq!(
            error(&["stats", "--exact"]),
            "Flag --exact is not valid for \"ace stats\""
        );
        assert_eq!(
            error(&["refs", "x", "--max", "3"]),
            "Flag --max is not valid for \"ace refs\""
        );
        assert_eq!(
            error(&["locate", "x", "--kinds", "class"]),
            "Flag --kinds is not valid for \"ace locate\""
        );
        assert_eq!(
            error(&["ls", "--level", "L1"]),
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
            error(&["search", "a", "b"]),
            "Unexpected argument for \"ace search\": b"
        );
        assert_eq!(
            error(&["stats", "x"]),
            "Unexpected argument for \"ace stats\": x"
        );
        assert_eq!(
            error(&["ls", "a", "b"]),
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
            error(&["query", "a", "b"]),
            "Unexpected argument for \"ace query\": b"
        );
        assert_eq!(
            error(&["query", "a", "--tree"]),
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
            error(&["reindex", "extra"]),
            "Unexpected argument for \"ace reindex\": extra"
        );
        assert_eq!(
            error(&["reindex", "--all"]),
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
            error(&["cache", "list", "--exact"]),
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
            error(&["embed", "--sample-size", "3"]),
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
        // Positionals reach the command, which prints the oracle's usage (E09).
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
            error(&["embed", "--exact"]),
            "Flag --exact is not valid for \"ace embed\""
        );
        assert_eq!(
            error(&["query", "x", "--model", "m"]),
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
            })
        );
    }
}
