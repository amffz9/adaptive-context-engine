//! Replay of `fixtures/embed-runs.json` through the binary: every recorded run of the embedding
//! scenarios (`a`, `c` and `r`), in the recorded order and with the file edits between them.
//! stdout is compared as parsed JSON or byte for byte as text, stderr byte for byte; timings and
//! the model loader's own error detail are masked on both sides. Also: a token-less query is
//! answered by the query vector in hybrid and dense mode.
//!
//! After an intended change to this output, `ACE_BLESS=1 cargo test -p ace-cli --test
//! embed_golden` re-records the file. Review the resulting diff before committing it.

#![expect(
    clippy::disallowed_methods,
    reason = "tests take their switches from the environment"
)]

mod support;

use ace_core::embedding::DEFAULT_EMBED_MODEL;
use ace_core::request::{Command, GlobalOptions, Request};
use ace_embed::fake::FakeEmbedder;
use ace_embed::{EmbedError, Embedder};
use ace_engine::commands::{RunEnv, open_context};
use ace_engine::embed::embed_project;
use ace_engine::indexer::NoHooks;
use ace_engine::location::Env;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(relative: &str) -> Value {
    let path = repo().join(relative);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A scratch directory standing in for the recorder's `/tmp/m3`: the root is `<base>/e1`, the
/// index of scenario `x` is `<base>/idx-x`.
struct Scratch {
    base: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "ace-embed-golden-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        let base = ace_engine::platform::canonicalize(&base).expect("canonical base");
        let fixture = read_json("crates/ace-cli/tests/fixtures/query-q1.json");
        for (relative, text) in fixture["fixture"].as_object().expect("fixture files") {
            write(
                &base.join("e1").join(relative),
                text.as_str().expect("text"),
            );
        }
        Scratch { base }
    }

    fn root(&self) -> PathBuf {
        self.base.join("e1")
    }

    fn index(&self, scenario: &str) -> PathBuf {
        self.base.join(format!("idx-{scenario}"))
    }

    /// `ace --root <root> <args>` with no `ACE_*` variable but the scenario's index and the
    /// run's own.
    fn run(
        &self,
        scenario: &str,
        args: &[String],
        vars: &[(String, String)],
    ) -> (i32, String, String) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ace"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("ACE_") {
                command.env_remove(key);
            }
        }
        command
            .arg("--root")
            .arg(self.root())
            .args(args)
            .current_dir(self.root())
            .env("ACE_INDEX_DIR", self.index(scenario));
        for (key, value) in vars {
            command.env(key, value);
        }
        let output = support::parity::run(&mut command);
        let unscratch = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes).replace(&self.base.to_string_lossy() as &str, "/tmp/m3")
        };
        (
            output.status.code().unwrap_or(-1),
            unscratch(&output.stdout),
            unscratch(&output.stderr),
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// The fake's vectors stored under the default model's name.
struct Renamed(FakeEmbedder);

impl Embedder for Renamed {
    fn model(&self) -> &str {
        DEFAULT_EMBED_MODEL
    }
    fn dimension(&self) -> usize {
        Embedder::dimension(&self.0)
    }
    fn max_chars(&self) -> usize {
        self.0.max_chars()
    }
    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.embed_documents(texts)
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.0.embed_query(text)
    }
}

/// The index is built by the binary, then embedded in-process under the default model's
/// name with the fake's 16-dim vectors.
fn write_default_model_vectors(scratch: &Scratch) {
    let (code, _, stderr) = scratch.run("r", &["stats".into(), "--quiet".into()], &[]);
    assert_eq!(code, 0, "{stderr}");
    let env = RunEnv {
        env: Env {
            ace_index_dir: Some(scratch.index("r").to_string_lossy().into_owned()),
            ..Env::default()
        },
        ..RunEnv::default()
    };
    let request = Request {
        global: GlobalOptions {
            json: true,
            quiet: true,
            root: Some(scratch.root().to_string_lossy().into_owned()),
        },
        command: Command::Stats,
    };
    let mut context =
        open_context(&request, &scratch.root(), &env, &mut NoHooks, true).expect("open the index");
    let outcome = embed_project(
        &mut context.store,
        &mut Renamed(FakeEmbedder::new(16)),
        false,
        &mut NoHooks,
    )
    .expect("embed");
    assert!(outcome.embedded > 0);
}

/// Removes the keys that depend on the machine, at any depth.
fn mask(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for key in ["elapsedMs", "cacheElapsedMs", "timings"] {
                map.remove(key);
            }
            map.values_mut().for_each(mask);
        }
        Value::Array(items) => items.iter_mut().for_each(mask),
        _ => {}
    }
}

/// `in 72ms` and `in 0.0s` style timings, which depend on the machine.
fn mask_timings(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(" in ") {
        out.push_str(&rest[..at + 4]);
        rest = &rest[at + 4..];
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if digits > 0 && (rest[digits..].starts_with("ms") || rest[digits..].starts_with('s')) {
            out.push_str("<t>");
            rest = &rest[digits..];
        }
    }
    out.push_str(rest);
    out
}

/// The loader's detail between `(... fetch it): ` and the hint is the runtime's own.
fn mask_loader_detail(text: &str) -> String {
    const START: &str = "(run with downloads enabled to fetch it): ";
    let (Some(start), Some(end)) = (text.find(START), text.find("\nHint: ")) else {
        return text.to_string();
    };
    let start = start + START.len();
    if end < start {
        return text.to_string();
    }
    format!("{}<detail>{}", &text[..start], &text[end..])
}

fn mask_loader_detail_json(value: &mut Value) {
    match value {
        Value::String(text) => *text = mask_loader_detail(text),
        Value::Object(map) => map.values_mut().for_each(mask_loader_detail_json),
        Value::Array(items) => items.iter_mut().for_each(mask_loader_detail_json),
        _ => {}
    }
}

/// The file edits applied before the run with this id.
fn edit_before(scratch: &Scratch, id: &str) {
    let root = scratch.root();
    let generated = |i: usize| {
        (
            format!("gen/g{i}.ts"),
            format!("export function generated{i}() {{}}\nexport const value{i} = {i};\n"),
        )
    };
    match id {
        "E05" => write(
            &root.join("lib/data.ts"),
            "export function getUsers() { return []; }\nfunction loadAccounts() { return []; }\nexport function saveAccounts() {}\n",
        ),
        "P01" => (0..21).for_each(|i| {
            let (path, text) = generated(i);
            write(&root.join(path), &text);
        }),
        "M01" => std::fs::remove_dir_all(root.join("gen")).expect("remove gen"),
        "M04" => write(&root.join(".ace.json"), "{\"embedModel\": \"\"}\n"),
        "M06" => write(&root.join(".ace.json"), "{\"embedModel\": \"nope\"}\n"),
        "N01" => std::fs::remove_file(root.join(".ace.json")).expect("remove .ace.json"),
        "R01" => {
            write_default_model_vectors(scratch);
            std::fs::create_dir_all(scratch.base.join("empty-models")).expect("mkdir");
        }
        _ => {}
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_str().expect("string").to_string())
        .collect()
}

#[test]
fn recorded_runs_replay() {
    // The recorded stderr carries POSIX root paths (`/tmp/m3/...`).
    if !ace_engine::platform::SEPARATOR_IS_SLASH {
        return;
    }
    const RECORDING: &str = "crates/ace-cli/tests/fixtures/embed-runs.json";
    let bless = std::env::var_os("ACE_BLESS").is_some_and(|value| !value.is_empty());
    let mut recorded = read_json(RECORDING);
    let scratch = Scratch::new("replay");
    let mut failures = Vec::new();
    let mut scenarios = std::collections::BTreeSet::new();
    let runs = recorded["runs"].as_array_mut().expect("runs");
    let total = runs.len();
    for run in runs {
        let id = run["id"].as_str().expect("id").to_string();
        let scenario = run["scenario"].as_str().expect("scenario").to_string();
        scenarios.insert(scenario.clone());
        edit_before(&scratch, &id);
        let args = strings(&run["args"]);
        let vars: Vec<(String, String)> = run["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(k, v)| {
                let value = v.as_str().expect("env value");
                let value = value.replace("/tmp/m3", &scratch.base.to_string_lossy());
                (k.clone(), value)
            })
            .collect();
        let (code, stdout, stderr) = scratch.run(&scenario, &args, &vars);
        let detail = scenario == "r";
        // JSON output is recorded as a value, text output as a string; both masked.
        let printed = match serde_json::from_str::<Value>(&stdout) {
            Ok(mut value) if value.is_object() => {
                mask(&mut value);
                if detail {
                    mask_loader_detail_json(&mut value);
                }
                value
            }
            _ => {
                let text = if detail {
                    mask_loader_detail(&stdout)
                } else {
                    stdout
                };
                Value::String(mask_timings(&text))
            }
        };
        let stderr = if detail {
            mask_loader_detail(&stderr)
        } else {
            stderr
        };
        let stderr = mask_timings(&stderr);
        if bless {
            run["exit"] = Value::from(code);
            run["stdout"] = printed;
            run["stderr"] = Value::String(stderr);
            continue;
        }
        let want_code = run["exit"].as_i64().expect("exit");
        if i64::from(code) != want_code {
            failures.push(format!("{id}: exit {code}, recorded {want_code}\n{stderr}"));
        }
        if printed != run["stdout"] {
            failures.push(format!(
                "{id}: stdout\n--- recorded\n{:#}\n--- now\n{printed:#}",
                run["stdout"]
            ));
        }
        let want_err = run["stderr"].as_str().expect("stderr");
        if want_err != stderr {
            failures.push(format!(
                "{id}: stderr\n--- recorded\n{want_err}--- now\n{stderr}"
            ));
        }
    }
    assert_eq!(
        scenarios.into_iter().collect::<Vec<_>>(),
        ["a", "c", "r"],
        "every recorded scenario replayed"
    );
    if bless {
        // serde_json's pretty output with its two-space indent halved.
        let text: String = serde_json::to_string_pretty(&recorded)
            .expect("serialises")
            .lines()
            .map(|line| {
                let indent = line.len() - line.trim_start_matches(' ').len();
                format!("{}{}\n", " ".repeat(indent / 2), &line[indent..])
            })
            .collect();
        std::fs::write(repo().join(RECORDING), text).expect("writes the recording");
    }
    assert!(
        failures.is_empty(),
        "{} of {total} runs differ:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// A token-less query is `not_found` lexically; hybrid and dense mode are answered by the query
/// vector alone.
#[test]
fn token_less_query_is_answered_by_the_query_vector() {
    let scratch = Scratch::new("q2");
    let fake = [("ACE_EMBEDDER".to_string(), "fake".to_string())];
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let (code, stdout, stderr) = scratch.run("q2", &args, &fake);
        let value: Value =
            serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout:?} {stderr:?}"));
        (code, value)
    };
    let (code, _) = run(&["embed", "--json", "--quiet"]);
    assert_eq!(code, 0);

    let (code, lexical) = run(&["query", "!!!", "--no-embed", "--json", "--quiet"]);
    assert_eq!(code, 3);
    assert_eq!(lexical["error"]["code"], "not_found");

    for (flag, mode) in [(None, "hybrid"), (Some("--embed-only"), "dense")] {
        let mut args = vec!["query", "!!!", "--json", "--quiet"];
        args.extend(flag);
        let (code, active) = run(&args);
        assert_eq!(code, 0, "{mode}: {active}");
        assert_eq!(active["data"]["mode"], mode);
        let results = active["data"]["results"].as_array().expect("results");
        assert!(!results.is_empty(), "{mode}");
        assert!(
            results.iter().all(|r| r.get("denseRank").is_some()),
            "{mode}: {active}"
        );
        if mode == "dense" {
            let ranks: Vec<i64> = results
                .iter()
                .map(|r| r["denseRank"].as_i64().expect("rank"))
                .collect();
            assert_eq!(ranks, [1, 2, 3, 4, 5]);
        }
    }
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
