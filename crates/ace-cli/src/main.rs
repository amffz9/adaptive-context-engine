//! Front end: the `ace` binary. Packet P8 owns this crate's sources.
//!
//! Flow: parse the arguments, run the command (`ace_engine::commands::run`), render the envelope,
//! map it to an exit code. Command errors go to stdout in both modes; only unexpected failures use
//! stderr.

mod args;
mod help;
mod mcp;
mod render;

use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{CliError, Envelope, ErrorCode, SCHEMA_VERSION};
use ace_core::request::Command;
use ace_embed::DefaultLoader;
use ace_engine::embed::EmbedSettings;
use ace_engine::indexer::{EMBED_PROGRESS_FALLBACK_MS, StderrHooks, progress_interval};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// `ACE_PROGRESS_INTERVAL_MS` fallback for indexing progress.
const PROGRESS_FALLBACK_MS: f64 = 5000.0;

/// What one invocation prints and returns.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outcome {
    stdout: String,
    stderr: String,
    code: i32,
}

impl Outcome {
    fn stdout(text: String, code: i32) -> Self {
        Outcome {
            stdout: text,
            stderr: String::new(),
            code,
        }
    }
}

fn render(envelope: &Envelope, json: bool) -> String {
    if json {
        render::render_json(envelope)
    } else {
        render::render_text(envelope)
    }
}

fn error_envelope(root: &str, command: &str, error: &CliError) -> Envelope {
    Envelope {
        ok: false,
        command: command.to_string(),
        root: root.to_string(),
        data: Value::Null,
        error: Some(error.to_body()),
        warnings: Vec::new(),
        suggestions: Vec::new(),
        stats: json!({}),
        schema_version: SCHEMA_VERSION,
    }
}

/// A parse failure: usage error, envelope command `help`, root is the working directory, and JSON
/// mode is decided by the literal `--json` token only.
fn parse_failure(argv: &[String], cwd: &str, message: &str) -> Outcome {
    let error = CliError::new(ErrorCode::Usage, message);
    let envelope = error_envelope(cwd, "help", &error);
    let json = argv.iter().any(|arg| arg == "--json");
    Outcome::stdout(render(&envelope, json), error.exit_code())
}

/// The result of running a command: an envelope, a reported command error, or an unexpected failure.
fn command_outcome(
    result: Result<Envelope, CliError>,
    command: &str,
    root: &str,
    json: bool,
) -> Outcome {
    match result {
        Ok(envelope) => Outcome::stdout(render(&envelope, json), 0),
        Err(error) if error.code == ErrorCode::Internal => {
            if json {
                let envelope = error_envelope(root, command, &error);
                Outcome::stdout(render::render_json(&envelope), 1)
            } else {
                Outcome {
                    stdout: String::new(),
                    stderr: format!("[ace] error: {}\n", error.message),
                    code: 1,
                }
            }
        }
        Err(error) => {
            let envelope = error_envelope(root, command, &error);
            Outcome::stdout(render(&envelope, json), error.exit_code())
        }
    }
}

fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Help { .. } => "help",
        Command::Inspect(_) => "inspect",
        Command::Locate(_) => "locate",
        Command::Search(_) => "search",
        Command::Refs(_) => "refs",
        Command::Grep(_) => "grep",
        Command::Query(_) => "query",
        Command::Ls(_) => "ls",
        Command::Stats => "stats",
        Command::Reindex => "reindex",
        Command::Cache(_) => "cache",
        Command::Embed(_) => "embed",
        Command::Benchmark(_) => "benchmark",
        Command::DumpIndex => "debug",
    }
}

/// The embedder settings of contract `embeddings.md` section 9.2, read through `var` (the process
/// environment in production): `ACE_EMBEDDER` exactly `fake`, `ACE_EMBED_MODEL` raw, the model
/// cache directory (`ACE_MODEL_CACHE`, else `<HOME>/.cache/ace/models`, both resolved against
/// `cwd`, else the password-database home) and `ACE_THREADS` when it is a positive integer.
fn embed_settings(cwd: &Path, var: impl Fn(&str) -> Option<String>) -> EmbedSettings {
    EmbedSettings::from_vars(cwd, var)
}

fn execute(argv: &[String], cwd: &Path) -> Outcome {
    let cwd_text = cwd.to_string_lossy().into_owned();
    let request = match args::parse_args(argv) {
        Ok(request) => request,
        Err(error) => return parse_failure(argv, &cwd_text, &error.message),
    };
    if let Command::Help { command } = &request.command {
        return Outcome::stdout(format!("{}\n", help::help_text(command.as_deref())), 0);
    }
    // Read once per process; both passes of a command share the throttle.
    let interval_var = std::env::var("ACE_PROGRESS_INTERVAL_MS").ok();
    let interval = progress_interval(interval_var.as_deref(), PROGRESS_FALLBACK_MS);
    let embed_interval = progress_interval(interval_var.as_deref(), EMBED_PROGRESS_FALLBACK_MS);
    let mut hooks =
        StderrHooks::stderr(request.global.quiet, interval).with_embed_interval(embed_interval);
    let mut env = ace_engine::commands::RunEnv::from_process(cwd);
    env.embed = embed_settings(cwd, |name| std::env::var(name).ok());
    if let Command::DumpIndex = request.command {
        // Hidden: newline-delimited JSON on stdout, errors as for any command.
        return match ace_engine::commands::dump_index(&request, cwd, &env, &mut hooks) {
            Ok(text) => Outcome::stdout(text, 0),
            Err(error) => {
                let root = hooks.label.clone().unwrap_or_else(|| cwd_text.clone());
                command_outcome(Err(error), "debug", &root, request.global.json)
            }
        };
    }
    let result = ace_engine::commands::run_with(&request, cwd, &env, &DefaultLoader, &mut hooks);
    // Node reports the resolved root, or the working directory when resolution failed.
    let root = hooks.label.clone().unwrap_or(cwd_text);
    command_outcome(
        result,
        command_name(&request.command),
        &root,
        request.global.json,
    )
}

/// Writes the outcome; a closed stdout pipe ends the process quietly.
fn emit(outcome: &Outcome) -> i32 {
    if !outcome.stdout.is_empty() {
        let mut stdout = std::io::stdout().lock();
        let written = stdout
            .write_all(outcome.stdout.as_bytes())
            .and_then(|()| stdout.flush());
        match written {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::BrokenPipe => return 0,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "[ace] error: {error}");
                return 1;
            }
        }
    }
    if !outcome.stderr.is_empty() {
        let _ = std::io::stderr().write_all(outcome.stderr.as_bytes());
    }
    outcome.code
}

fn main() {
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg: OsString| arg.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // Temporary (removed at cutover): `ACE_COMPAT` turns registered deviations off and
    // `ACE_DEVIATION_TRACE` names a file that receives every deviation fired in this process.
    for entry in deviation::unknown_compat_entries() {
        eprintln!("[ace] ACE_COMPAT: unknown deviation {entry:?} ignored");
    }
    let trace = deviation::trace_target();
    // Deviation `T2`: `ace mcp` serves the lookups as MCP tools on stdio until stdin closes.
    if argv.first().map(String::as_str) == Some("mcp") && deviation::active(Deviation::T2) {
        deviation::fired(Deviation::T2);
        let code = match mcp::parse(&argv, &cwd) {
            Ok(root) => mcp::serve(root.as_deref(), &mut |line: &[String]| {
                let outcome = execute(line, &cwd);
                (outcome.stdout, outcome.code)
            }),
            Err(message) => {
                eprintln!("{message}");
                2
            }
        };
        std::process::exit(code);
    }
    let outcome = execute(&argv, &cwd);
    let code = emit(&outcome);
    if let Some(file) = trace
        && let Err(error) = deviation::write_trace(&file)
    {
        eprintln!(
            "[ace] could not write the deviation trace {}: {error}",
            file.display()
        );
    }
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn parse_failures_use_command_help_and_the_cwd() {
        let outcome = parse_failure(
            &strings(&["search", "x", "--bogus"]),
            "/work",
            "Unknown flag: --bogus",
        );
        assert_eq!(outcome.stdout, "Unknown flag: --bogus\n");
        assert_eq!(outcome.stderr, "");
        assert_eq!(outcome.code, 2);

        let outcome = parse_failure(
            &strings(&["search", "x", "--bogus", "--json"]),
            "/work",
            "Unknown flag: --bogus",
        );
        let parsed: Value = serde_json::from_str(&outcome.stdout).expect("json");
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["command"], "help");
        assert_eq!(parsed["root"], "/work");
        assert_eq!(parsed["data"], Value::Null);
        assert_eq!(parsed["error"]["code"], "usage");
        assert_eq!(parsed["error"]["message"], "Unknown flag: --bogus");
        assert_eq!(outcome.code, 2);
    }

    #[test]
    fn only_the_literal_json_token_counts_for_parse_failures() {
        let outcome = parse_failure(
            &strings(&["search", "--json=true", "--bogus"]),
            "/work",
            "Unknown flag: --bogus",
        );
        assert_eq!(outcome.stdout, "Unknown flag: --bogus\n");
    }

    #[test]
    fn command_errors_go_to_stdout_with_their_exit_code() {
        let error = CliError::new(ErrorCode::NoMatch, "No symbols matching \"x\" found.");
        let text = command_outcome(Err(error.clone()), "search", "/r", false);
        assert_eq!(text.stdout, "No symbols matching \"x\" found.\n");
        assert_eq!(text.stderr, "");
        assert_eq!(text.code, 4);

        let json = command_outcome(Err(error), "search", "/r", true);
        let parsed: Value = serde_json::from_str(&json.stdout).expect("json");
        assert_eq!(parsed["command"], "search");
        assert_eq!(parsed["root"], "/r");
        assert_eq!(parsed["error"]["code"], "no_match");
        assert_eq!(json.code, 4);
    }

    #[test]
    fn exit_codes_follow_the_error_code() {
        for (code, expected) in [
            (ErrorCode::Usage, 2),
            (ErrorCode::NotFound, 3),
            (ErrorCode::Unsupported, 3),
            (ErrorCode::EmbedUnavailable, 5),
        ] {
            let outcome = command_outcome(Err(CliError::new(code, "m")), "ls", "/r", false);
            assert_eq!(outcome.code, expected);
            assert_eq!(outcome.stdout, "m\n");
        }
    }

    #[test]
    fn unexpected_failures_use_stderr_in_text_mode_and_an_envelope_in_json_mode() {
        let error = CliError::new(ErrorCode::Internal, "disk on fire");
        let text = command_outcome(Err(error.clone()), "stats", "/r", false);
        assert_eq!(text.stdout, "");
        assert_eq!(text.stderr, "[ace] error: disk on fire\n");
        assert_eq!(text.code, 1);

        let json = command_outcome(Err(error), "stats", "/r", true);
        assert_eq!(json.stderr, "");
        assert_eq!(json.code, 1);
        let parsed: Value = serde_json::from_str(&json.stdout).expect("json");
        assert_eq!(parsed["error"]["code"], "internal");
    }

    #[test]
    fn success_renders_text_or_json_with_exit_zero() {
        let envelope = Envelope {
            ok: true,
            command: "locate".into(),
            root: "/r".into(),
            data: json!({"query": "a", "results": [{"file": "a.ts"}]}),
            error: None,
            warnings: vec![],
            suggestions: vec![],
            stats: json!({"resultCount": 1}),
            schema_version: SCHEMA_VERSION,
        };
        let text = command_outcome(Ok(envelope.clone()), "locate", "/r", false);
        assert_eq!(text, Outcome::stdout("a.ts\n".into(), 0));
        let json = command_outcome(Ok(envelope), "locate", "/r", true);
        assert!(json.stdout.starts_with("{\n  \"ok\": true,\n"));
        assert!(json.stdout.ends_with("}\n"));
    }

    #[test]
    fn help_and_unknown_commands_do_not_reach_the_engine() {
        let cwd = Path::new("/work");
        let help = execute(&strings(&["--help"]), cwd);
        assert_eq!(help.code, 0);
        assert!(
            help.stdout
                .starts_with("ace \u{2014} Adaptive Context Engine\n")
        );
        assert!(help.stdout.ends_with("Only changed files are re-parsed.\n"));

        let json_help = execute(&strings(&["--json"]), cwd);
        assert_eq!(json_help.stdout, help.stdout);

        let unknown = execute(&strings(&["bogus"]), cwd);
        assert_eq!(unknown.code, 2);
        assert!(
            unknown
                .stdout
                .starts_with("Unknown command: bogus\n\nace \u{2014} ")
        );
    }

    #[test]
    fn embed_settings_come_from_the_environment() {
        let read = |pairs: &'static [(&'static str, &'static str)]| {
            embed_settings(Path::new("/work"), move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            })
        };
        let settings = read(&[
            ("ACE_EMBEDDER", "fake"),
            ("ACE_EMBED_MODEL", " BAAI/bge-small-en-v1.5 "),
            ("ACE_MODEL_CACHE", "models"),
            ("ACE_THREADS", " 3 "),
            ("HOME", "/home/u"),
        ]);
        assert_eq!(
            settings,
            EmbedSettings {
                fake: true,
                env_model: Some(" BAAI/bge-small-en-v1.5 ".into()),
                cache_dir: PathBuf::from("/work/models"),
                threads: Some(3),
                ..EmbedSettings::default()
            }
        );

        let settings = read(&[
            ("ACE_EMBEDDER", "Fake"),
            ("ACE_THREADS", "0"),
            ("HOME", "/home/u"),
        ]);
        assert!(!settings.fake);
        assert_eq!(settings.env_model, None);
        assert_eq!(settings.threads, None);
        assert_eq!(
            settings.cache_dir,
            PathBuf::from("/home/u/.cache/ace/models")
        );
        // An empty `ACE_MODEL_CACHE` falls back to `HOME`, resolved against the cwd.
        let settings = read(&[("ACE_MODEL_CACHE", ""), ("HOME", "h"), ("ACE_THREADS", "x")]);
        assert_eq!(
            settings.cache_dir,
            PathBuf::from("/work/h/.cache/ace/models")
        );
        assert_eq!(settings.threads, None);
    }

    #[test]
    fn progress_interval_reads_like_the_oracle() {
        use std::time::Duration;
        let read = |value| progress_interval(value, PROGRESS_FALLBACK_MS);
        assert_eq!(read(None), Duration::from_millis(5000));
        assert_eq!(read(Some("250")), Duration::from_millis(250));
        assert_eq!(read(Some("0")), Duration::ZERO);
        assert_eq!(read(Some("")), Duration::ZERO);
        assert_eq!(read(Some("0x0")), Duration::ZERO);
        assert_eq!(read(Some("0x10")), Duration::from_millis(16));
        assert_eq!(read(Some(" 1e2 ")), Duration::from_millis(100));
        assert_eq!(read(Some("-1")), Duration::from_millis(5000));
        assert_eq!(read(Some("Infinity")), Duration::from_millis(5000));
        assert_eq!(read(Some("abc")), Duration::from_millis(5000));
    }
}
