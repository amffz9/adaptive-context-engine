//! A test-only stand-in for the `ace reindex` / `ace cache` front end until the CLI wiring packet
//! lands: a minimal argument parser, the engine functions of `ace_engine::maintenance`, and the
//! oracle's text/JSON rendering and exit codes. The environment is passed in, never read from the
//! process, so differential tests can run many scenarios in one process.

use ace_core::envelope::{CliError, Envelope, ErrorCode, SCHEMA_VERSION};
use ace_engine::commands::RunEnv;
use ace_engine::indexer::{IndexOptions, StderrHooks, progress_interval};
use ace_engine::location::{self, Env};
use ace_engine::maintenance::{
    CacheRequest, ReindexRequest, cmd_reindex, render_cache_text, render_reindex_text, run_cache,
};
use std::collections::BTreeMap;
use std::path::Path;

/// What the process would have printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Default)]
struct Parsed {
    command: String,
    positionals: Vec<String>,
    flags: Vec<(String, String)>,
}

impl Parsed {
    fn last(&self, key: &str) -> Option<String> {
        self.flags
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    }
    fn has(&self, key: &str) -> bool {
        self.last(key).is_some_and(|value| value != "false")
    }
}

const VALUE_FLAGS: [&str; 2] = ["root", "older-than"];

fn parse(argv: &[&str]) -> Parsed {
    let mut parsed = Parsed::default();
    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index];
        if let Some(flag) = arg.strip_prefix("--") {
            let (name, value) = match flag.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (flag.to_string(), None),
            };
            let value = match value {
                Some(value) => value,
                None if VALUE_FLAGS.contains(&name.as_str()) => {
                    index += 1;
                    argv.get(index).map(|v| v.to_string()).unwrap_or_default()
                }
                None => "true".to_string(),
            };
            parsed.flags.push((name, value));
        } else if parsed.command.is_empty() {
            parsed.command = arg.to_string();
        } else {
            parsed.positionals.push(arg.to_string());
        }
        index += 1;
    }
    parsed
}

/// The `RunEnv` and progress interval a process with exactly `vars` would read.
pub fn run_env(vars: &BTreeMap<String, String>) -> (RunEnv, Option<String>) {
    let var = |name: &str| vars.get(name).cloned();
    let env = Env {
        ace_root: var("ACE_ROOT"),
        ace_index_dir: var("ACE_INDEX_DIR"),
        xdg_cache_home: var("XDG_CACHE_HOME"),
        home: var("HOME"),
        any_git_var: vars.keys().any(|key| key.starts_with("GIT_")),
    };
    let index = IndexOptions {
        threads: location::worker_count(var("ACE_THREADS").as_deref()),
        trace: var("ACE_TRACE_STAGES").as_deref() == Some("1"),
    };
    (
        RunEnv {
            env,
            index,
            embed: Default::default(),
        },
        var("ACE_PROGRESS_INTERVAL_MS"),
    )
}

fn render_json(envelope: &Envelope) -> String {
    serde_json::to_string_pretty(envelope).unwrap_or_default()
}

fn error_envelope(command: &str, root: &str, error: &CliError) -> Envelope {
    Envelope {
        ok: false,
        command: command.to_string(),
        root: root.to_string(),
        data: serde_json::Value::Null,
        error: Some(error.to_body()),
        warnings: Vec::new(),
        suggestions: Vec::new(),
        stats: serde_json::json!({}),
        schema_version: SCHEMA_VERSION,
    }
}

/// Runs `ace <argv>` for `reindex` and `cache` in `cwd` with exactly the variables `vars`.
pub fn run(argv: &[&str], cwd: &Path, vars: &BTreeMap<String, String>) -> Output {
    let parsed = parse(argv);
    let json = parsed.has("json");
    let quiet = parsed.has("quiet");
    let (env, interval) = run_env(vars);
    let mut hooks = StderrHooks::new(
        quiet,
        progress_interval(interval.as_deref(), 5000.0),
        Vec::new(),
    );
    let root_flag = parsed.last("root").filter(|root| !root.is_empty());
    let result = match parsed.command.as_str() {
        "reindex" => cmd_reindex(&ReindexRequest { root: root_flag }, cwd, &env, &mut hooks),
        "cache" => run_cache(
            &CacheRequest {
                positionals: parsed.positionals.clone(),
                all: parsed.has("all"),
                older_than: parsed.last("older-than"),
                root: parsed.last("root"),
            },
            cwd,
            &env.env,
            location::now_ms(),
            &mut hooks,
        ),
        other => Err(CliError::new(
            ErrorCode::Usage,
            format!("harness: unsupported command {other}"),
        )),
    };
    let root = hooks
        .label
        .clone()
        .unwrap_or_else(|| cwd.to_string_lossy().into_owned());
    let mut stderr = String::from_utf8_lossy(&hooks.into_inner()).into_owned();
    let (code, stdout) = match result {
        Ok(envelope) => {
            let body = if json {
                render_json(&envelope)
            } else {
                let text = match envelope.command.as_str() {
                    "reindex" => render_reindex_text(&envelope.data),
                    _ => render_cache_text(&envelope.data),
                };
                ace_core::text::js_trim_end(&text).to_string()
            };
            (0, format!("{body}\n"))
        }
        Err(error) => {
            let envelope = error_envelope(&parsed.command, &root, &error);
            if json {
                (error.exit_code(), format!("{}\n", render_json(&envelope)))
            } else if error.code == ErrorCode::Internal {
                stderr.push_str(&format!("[ace] error: {}\n", error.message));
                (1, String::new())
            } else {
                (error.exit_code(), format!("{}\n", error.message))
            }
        }
    };
    Output {
        code,
        stdout,
        stderr,
    }
}
