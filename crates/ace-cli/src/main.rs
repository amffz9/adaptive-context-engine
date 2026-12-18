//! Front end: the `ace` binary.
//!
//! Flow: parse the arguments, offer the command to the daemon when it is on ([`client`]), else
//! run the command (`ace_engine::commands::run`), render the envelope, map it to an exit code.
//! Command errors go to stdout in both modes; only unexpected failures use stderr.

// The front end returns errors too; it alone may print (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod args;
mod client;
#[cfg(test)]
mod core_tests;
mod daemon;
mod help;
mod mcp;
mod render;
mod setup;

use ace_core::envelope::{CliError, Envelope, ErrorCode, SCHEMA_VERSION};
use ace_core::request::{Command, GlobalOptions, Request};
use ace_daemon::embed_link::process::{ProcessWorker, WORKER_ARGS};
use ace_daemon::embed_link::worker::{self, WorkerExit, WorkerSettings};
use ace_daemon::session_pool::SessionPool;
use ace_daemon::{
    Core, CoreSettings, FrontEnd, JobHooks, JobParts, LinkEvent, LongCommand, OnLinkEvent,
};
use ace_embed::{DefaultLoader, EmbedderLoader};
use ace_engine::commands::EnvVars;
use ace_engine::host::{IndexHost, OneShotIndex, OneShotWithRoot, ResolvedRoot};
use ace_engine::indexer::{EMBED_PROGRESS_FALLBACK_MS, IndexHooks, StderrHooks, progress_interval};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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

/// What a command runs with: one-shot's own hooks, index host and loader, or those of a job in the
/// server core. The command body is the same either way.
trait Services {
    type Hooks: IndexHooks;
    /// The command's hooks: `--quiet` and the two progress intervals.
    fn hooks(&self, quiet: bool, interval: Duration, embed_interval: Duration) -> Self::Hooks;
    /// The resolved root, once the command found it.
    fn label(hooks: &Self::Hooks) -> Option<String>;
    fn host(&self) -> Arc<dyn IndexHost>;
    fn loader(&self) -> &dyn EmbedderLoader;
}

/// One-shot: stderr hooks, a new connection, the default loader, and the root when the client
/// already resolved it.
#[derive(Debug, Default)]
struct OneShot {
    root: Option<ResolvedRoot>,
}

impl Services for OneShot {
    type Hooks = StderrHooks;

    fn hooks(&self, quiet: bool, interval: Duration, embed_interval: Duration) -> StderrHooks {
        StderrHooks::stderr(quiet, interval).with_embed_interval(embed_interval)
    }

    fn label(hooks: &StderrHooks) -> Option<String> {
        hooks.label.clone()
    }

    fn host(&self) -> Arc<dyn IndexHost> {
        match &self.root {
            Some(root) => Arc::new(OneShotWithRoot(root.clone())),
            None => Arc::new(OneShotIndex),
        }
    }

    fn loader(&self) -> &dyn EmbedderLoader {
        &DefaultLoader
    }
}

/// A job in the server core: kept connections, kept matrices, loaded models, the writer gate.
impl Services for JobParts {
    type Hooks = JobHooks;

    fn hooks(&self, quiet: bool, interval: Duration, embed_interval: Duration) -> JobHooks {
        JobParts::hooks(self, quiet, interval, embed_interval)
    }

    fn label(hooks: &JobHooks) -> Option<String> {
        hooks.label()
    }

    fn host(&self) -> Arc<dyn IndexHost> {
        Arc::clone(JobParts::host(self))
    }

    fn loader(&self) -> &dyn EmbedderLoader {
        JobParts::loader(self)
    }
}

/// Runs one command line for a request whose working directory is `cwd` and whose environment
/// is `vars`. Reads no process state, so `ace mcp` can serve many requests in one process.
fn execute(argv: &[String], cwd: &Path, vars: &EnvVars) -> Outcome {
    execute_resolved(argv, cwd, vars, None)
}

/// [`execute`] one-shot with the root its caller resolved for the same request, if any.
fn execute_resolved(
    argv: &[String],
    cwd: &Path,
    vars: &EnvVars,
    root: Option<ResolvedRoot>,
) -> Outcome {
    execute_with(argv, cwd, vars, &OneShot { root })
}

/// [`execute`] with the hooks, index host and loader of `services`.
fn execute_with<S: Services>(argv: &[String], cwd: &Path, vars: &EnvVars, services: &S) -> Outcome {
    let cwd_text = cwd.to_string_lossy().into_owned();
    let request = match args::parse_args(argv) {
        Ok(request) => request,
        Err(error) => return parse_failure(argv, &cwd_text, &error.message),
    };
    if let Command::Help { command } = &request.command {
        return Outcome::stdout(format!("{}\n", help::help_text(command.as_deref())), 0);
    }
    // Read once per process; both passes of a command share the throttle.
    let interval_var = vars.get("ACE_PROGRESS_INTERVAL_MS").cloned();
    let interval = progress_interval(interval_var.as_deref(), PROGRESS_FALLBACK_MS);
    let embed_interval = progress_interval(interval_var.as_deref(), EMBED_PROGRESS_FALLBACK_MS);
    let mut hooks = services.hooks(request.global.quiet, interval, embed_interval);
    let env = ace_engine::commands::RunEnv::from_vars(cwd, vars);
    if let Command::DumpIndex = request.command {
        // Hidden: newline-delimited JSON on stdout, errors as for any command.
        return match ace_engine::commands::dump_index(&request, cwd, &env, &mut hooks) {
            Ok(text) => Outcome::stdout(text, 0),
            Err(error) => {
                let root = S::label(&hooks).unwrap_or_else(|| cwd_text.clone());
                command_outcome(Err(error), "debug", &root, request.global.json)
            }
        };
    }
    let result = ace_engine::commands::run_in(
        &request,
        cwd,
        &env,
        services.loader(),
        &mut hooks,
        &services.host(),
    );
    // The envelope reports the resolved root, or the working directory when resolution failed.
    let root = S::label(&hooks).unwrap_or(cwd_text);
    command_outcome(result, request.command.name(), &root, request.global.json)
}

impl From<Outcome> for ace_daemon::Outcome {
    fn from(outcome: Outcome) -> Self {
        ace_daemon::Outcome {
            stdout: outcome.stdout,
            stderr: outcome.stderr,
            code: outcome.code,
        }
    }
}

/// The front end as the server core sees it: [`execute_with`], and the parse of `embed` and
/// `reindex` that decides whether two of them are the same command.
#[derive(Debug, Clone, Copy)]
struct Cli;

impl FrontEnd for Cli {
    fn execute(
        &self,
        argv: &[String],
        cwd: &Path,
        vars: &EnvVars,
        parts: &JobParts,
    ) -> ace_daemon::Outcome {
        execute_with(argv, cwd, vars, parts).into()
    }

    fn long_command(&self, argv: &[String]) -> Option<LongCommand> {
        let request = args::parse_args(argv).ok()?;
        let force = match &request.command {
            Command::Embed(embed) => embed.force,
            Command::Reindex => false,
            _ => return None,
        };
        let root_arg = request.global.root.clone();
        // Equal parses without the root are the same command (the core compares roots).
        let unrooted = Request {
            global: GlobalOptions {
                root: None,
                ..request.global
            },
            command: request.command,
        };
        Some(LongCommand {
            args: format!("{unrooted:?}"),
            root_arg,
            force,
        })
    }
}

/// A server core that runs commands through [`execute_with`], its sessions in-process (tests; the
/// host adds its worker with [`with_worker`]).
fn new_core(settings: CoreSettings) -> Core {
    Core::new(settings, Arc::new(Cli))
}

/// `core` with its sessions in an embedding worker: `<exe> daemon worker`, whose stderr lines go
/// to this process's stderr. With `trace`, the worker's start and end are written there too.
fn with_worker(core: Core, exe: PathBuf, trace: bool) -> Core {
    let spawner = ProcessWorker {
        exe,
        on_stderr: Arc::new(|line: &str| {
            let _ = writeln!(std::io::stderr(), "{line}");
        }),
    };
    let on_event: Option<Arc<OnLinkEvent>> = trace.then(|| {
        Arc::new(|event: LinkEvent| {
            let line = match event {
                LinkEvent::Started { pid } => format!("[ace] worker: started (pid {pid})"),
                LinkEvent::Ended { pid: Some(pid) } => format!("[ace] worker: ended (pid {pid})"),
                LinkEvent::Ended { pid: None } => "[ace] worker: ended".to_string(),
            };
            let _ = writeln!(std::io::stderr(), "{line}");
        }) as Arc<OnLinkEvent>
    });
    core.with_worker(Arc::new(spawner), on_event)
}

/// `ace daemon worker` (hidden): the embedding worker of the host (`ace mcp` or the daemon) that
/// started it, serving its sessions on stdin and stdout until stdin ends. It ends itself when a
/// model call does not stop after it was terminated, or a load runs too long.
fn serve_worker() -> i32 {
    let settings = WorkerSettings::default();
    let mut input = std::io::stdin().lock();
    worker::serve(
        &mut input,
        Box::new(std::io::stdout()),
        Arc::new(SessionPool::default()),
        settings,
        std::process::id(),
        Arc::new(move |cause: WorkerExit| {
            let _ = writeln!(std::io::stderr(), "{}", cause.describe(&settings));
            std::process::exit(3);
        }),
    );
    0
}

/// `ace mcp`: with `ACE_NO_DAEMON=1` every tool call runs afresh as one-shot; otherwise each tool
/// call goes to the daemon when it is on for it (started from `exe` when none runs), and else, or
/// when no daemon answers, to the process's own server core, with its models in an embedding
/// worker (`ACE_DAEMON_TRACE=1` writes the lines of each tool call, the worker's start and end,
/// and the core's report on exit, to stderr).
fn serve_mcp(root: Option<&str>, cwd: &Path, vars: &EnvVars, exe: Option<PathBuf>) -> i32 {
    let one_shot: Arc<mcp::OneShot> = {
        let (cwd, vars) = (cwd.to_path_buf(), vars.clone());
        Arc::new(move |line: &[String]| execute(line, &cwd, &vars).into())
    };
    if vars.get("ACE_NO_DAEMON").map(String::as_str) == Some("1") {
        return mcp::serve(root, &mut |line: &[String]| {
            let outcome = one_shot(line);
            (mcp::call_text(&outcome), outcome.code)
        });
    }
    let trace = vars.get("ACE_DAEMON_TRACE").map(String::as_str) == Some("1");
    let core = new_core(CoreSettings::from_vars(vars));
    let core = Arc::new(match exe.clone() {
        Some(exe) => with_worker(core, exe, trace),
        // Without its own path the host cannot start a worker: models load in-process.
        None => core,
    });
    let context = Arc::new(mcp::Context {
        cwd: cwd.to_path_buf(),
        vars: vars.clone(),
        exe,
    });
    let code = mcp::serve_core(root, &core, &context, &one_shot, trace);
    if trace {
        let _ = writeln!(std::io::stderr(), "{}", core.report());
    }
    code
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

/// Tells `ace-embed` this process's Windows directory, where the loader finds the DLLs the `ace`
/// binary delay-loads (`build.rs`); every mode, the embedding worker included, starts here.
#[expect(
    clippy::disallowed_methods,
    reason = "the DLL search directory is the loading process's, not a request's"
)]
fn record_windows_dir() {
    ace_embed::dll_dirs::set_windows_dir(
        std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir")),
    );
}

#[expect(
    clippy::disallowed_methods,
    reason = "the front end reads the process working directory once"
)]
fn main() {
    record_windows_dir();
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg: OsString| arg.to_string_lossy().into_owned())
        .collect();
    // The embedding worker of an `ace mcp` (hidden).
    if argv.iter().map(String::as_str).eq(WORKER_ARGS) {
        std::process::exit(serve_worker());
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let vars = ace_engine::commands::process_vars();
    if argv.first().is_some_and(|arg| arg == "setup") {
        std::process::exit(setup::main(&argv[1..], &cwd, &vars));
    }
    // `ace daemon status|stop|jobs|cancel`, and `run` (hidden): a daemon in the foreground.
    if argv.first().map(String::as_str) == Some("daemon") {
        std::process::exit(daemon::main(
            &argv,
            &cwd,
            &vars,
            std::env::current_exe().ok(),
        ));
    }
    // `ace mcp` serves the lookups as MCP tools on stdio until stdin closes.
    if argv.first().map(String::as_str) == Some("mcp") {
        let code = match mcp::parse(&argv, &cwd) {
            Ok(root) => serve_mcp(root.as_deref(), &cwd, &vars, std::env::current_exe().ok()),
            Err(message) => {
                eprintln!("{message}");
                2
            }
        };
        std::process::exit(code);
    }
    let exe = std::env::current_exe().ok();
    std::process::exit(client::run(&argv, &cwd, &vars, exe.as_deref()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_engine::embed::EmbedSettings;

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

    /// One process serves two requests that carry different environments (index directory,
    /// root, model cache) and each gets what a separate process would have printed.
    #[test]
    fn each_request_runs_with_its_own_environment() {
        let base = std::env::temp_dir().join(format!("ace-two-envs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for name in ["one", "two"] {
            std::fs::create_dir_all(base.join(name)).expect("mkdir");
            std::fs::write(
                base.join(name).join(format!("{name}.ts")),
                format!(
                    "export const {name} = 1;
"
                ),
            )
            .expect("write");
        }
        let run = |name: &str| {
            let vars: EnvVars = [
                ("ACE_INDEX_DIR", base.join(format!("idx-{name}"))),
                ("ACE_ROOT", base.join(name)),
                ("ACE_MODEL_CACHE", base.join(format!("models-{name}"))),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string_lossy().into_owned()))
            .collect();
            execute(
                &strings(&["locate", name, "--json", "--quiet"]),
                &base,
                &vars,
            )
        };
        let one = run("one");
        let two = run("two");
        assert_eq!(one.code, 0, "{}", one.stdout);
        assert_eq!(two.code, 0, "{}", two.stdout);
        assert!(one.stdout.contains("one.ts") && !one.stdout.contains("two.ts"));
        assert!(two.stdout.contains("two.ts") && !two.stdout.contains("one.ts"));
        assert!(base.join("idx-one").is_dir() && base.join("idx-two").is_dir());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn help_and_unknown_commands_do_not_reach_the_engine() {
        let cwd = Path::new("/work");
        let vars = EnvVars::new();
        let help = execute(&strings(&["--help"]), cwd, &vars);
        assert_eq!(help.code, 0);
        assert!(
            help.stdout
                .starts_with("ace \u{2014} Adaptive Context Engine\n")
        );
        assert!(help.stdout.ends_with("Only changed files are re-parsed.\n"));

        let json_help = execute(&strings(&["--json"]), cwd, &vars);
        assert_eq!(json_help.stdout, help.stdout);

        let unknown = execute(&strings(&["bogus"]), cwd, &vars);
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
            EmbedSettings::from_vars(Path::new("/work"), move |name: &str| {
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
                cache_explicit: true,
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
        assert!(!settings.cache_explicit);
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
        assert!(!settings.cache_explicit);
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
