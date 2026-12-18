//! `ace embed` and hybrid `query` through the binary: `query` falls back to lexical when vectors
//! exist but the model cache is missing, and a smoke test of `embed` then hybrid and embed-only
//! `query` with the fake.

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
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A copy of `tests/fixtures/cpp-project` and an index directory under a fresh temporary directory.
struct Scratch {
    base: PathBuf,
    root: PathBuf,
    index: PathBuf,
}

impl Scratch {
    fn cpp() -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "ace-cli-embed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        let base = ace_engine::platform::canonicalize(&base).expect("canonical base");
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("mkdir root");
        let fixture =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/cpp-project");
        for entry in std::fs::read_dir(fixture).expect("fixture") {
            let entry = entry.expect("entry");
            std::fs::copy(entry.path(), root.join(entry.file_name())).expect("copy");
        }
        Scratch {
            index: base.join("idx"),
            base,
            root,
        }
    }

    /// Runs `ace --root <root> <args>` with only the embedding variables in `vars`.
    fn run(&self, args: &[&str], vars: &[(&str, &str)]) -> (i32, String, String) {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .arg("--root")
            .arg(&self.root)
            .args(args)
            .current_dir(&self.root)
            .env("ACE_INDEX_DIR", &self.index)
            .env("ACE_NO_DAEMON", "1")
            .env("ACE_MODEL_CACHE", self.base.join("models"))
            .env_remove("ACE_ROOT")
            .env_remove("ACE_EMBEDDER")
            .env_remove("ACE_EMBED_MODEL")
            .env_remove("ACE_PROGRESS_INTERVAL_MS")
            .env_remove("ACE_TRACE_STAGES");
        for (key, value) in vars {
            command.env(key, value);
        }
        let output = support::parity::run(&mut command);
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    fn json(&self, args: &[&str], vars: &[(&str, &str)]) -> (i32, Value, String) {
        let (code, stdout, stderr) = self.run(args, vars);
        let parsed = serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("{error}: {stdout:?} {stderr:?}"));
        (code, parsed, stderr)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// The fake's vectors stored under another model name (`{ ...fake, model: DEFAULT_EMBED_MODEL }`).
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

const FAKE: &[(&str, &str)] = &[("ACE_EMBEDDER", "fake")];

#[test]
fn query_falls_back_to_lexical_when_vectors_exist_but_the_model_cache_is_missing() {
    let scratch = Scratch::cpp();
    // Index and embed in-process, into the index the binary will open.
    let env = RunEnv {
        env: Env {
            ace_index_dir: Some(scratch.index.to_string_lossy().into_owned()),
            ..Env::default()
        },
        ..RunEnv::default()
    };
    let request = Request {
        global: GlobalOptions {
            json: true,
            quiet: true,
            root: Some(scratch.root.to_string_lossy().into_owned()),
        },
        command: Command::Stats,
    };
    let mut context =
        open_context(&request, &scratch.root, &env, &mut NoHooks, true).expect("open the index");
    let outcome = embed_project(
        &mut context.store,
        &mut Renamed(FakeEmbedder::new(16)),
        false,
        &mut NoHooks,
    )
    .expect("embed");
    assert!(outcome.embedded > 0);
    drop(context);

    let missing = scratch.root.join("missing-model-cache");
    let model_config = DEFAULT_EMBED_MODEL
        .split('/')
        .fold(missing.clone(), |path, part| path.join(part))
        .join("config.json");
    let missing = missing.to_string_lossy();
    let env = [("ACE_MODEL_CACHE", missing.as_ref())];
    let (code, noisy, stderr) = scratch.json(&["query", "draw", "--json"], &env);
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stderr.contains("embedding model unavailable, using lexical search"),
        "{stderr}"
    );
    assert_eq!(noisy["data"]["mode"], "lexical");

    let (code, silent, stderr) = scratch.json(&["query", "draw", "--json", "--quiet"], &env);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(silent["data"]["mode"], "lexical");

    let (code, dense_only, _) = scratch.json(
        &["query", "draw", "--embed-only", "--json", "--quiet"],
        &env,
    );
    assert_eq!(code, 5);
    assert_eq!(dense_only["error"]["code"], "embed_unavailable");
    // The detail names the first missing file of the empty cache.
    let message = dense_only["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!(
            "embed_model_unavailable: {DEFAULT_EMBED_MODEL} could not be loaded (run with downloads enabled to fetch it): model file not found: {}\nHint: ",
            model_config.display()
        )),
        "{message}"
    );

    // Under the fake the stored 16-dim vectors answer.
    let (code, fake, _) = scratch.json(
        &["query", "draw", "--embed-only", "--json", "--quiet"],
        FAKE,
    );
    assert_eq!(code, 0);
    assert_eq!(fake["data"]["mode"], "dense");
}

fn has_lines(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

#[test]
fn embed_then_hybrid_and_embed_only_query_with_the_fake() {
    let scratch = Scratch::cpp();
    let (code, stdout, stderr) = scratch.run(&["embed", "--quiet"], FAKE);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stderr, "");
    let line = stdout.trim_end();
    assert!(
        line.starts_with("Embedded ")
            && line
                .contains(" reused from cache) with fake [q8, dim 16, device cpu, batch 16] in ")
            && line.ends_with('s'),
        "{stdout}"
    );

    // Progress lines on stderr without `--quiet`, the first one always printed.
    let (code, _, stderr) = scratch.run(&["embed"], FAKE);
    assert_eq!(code, 0);
    assert_eq!(stderr, "Embedding 0/0\u{2026}\n");

    let (code, again, _) = scratch.json(&["embed", "--json", "--quiet"], FAKE);
    assert_eq!(code, 0);
    assert_eq!(again["command"], "embed");
    assert_eq!(
        (
            &again["data"]["model"],
            &again["data"]["dim"],
            &again["data"]["embedded"],
            &again["data"]["reused"],
            &again["data"]["total"]
        ),
        (
            &Value::from("fake"),
            &Value::from(16),
            &Value::from(0),
            &Value::from(0),
            &Value::from(0)
        )
    );
    assert!(again["data"]["elapsedMs"].is_number());

    let (_, stats, _) = scratch.run(&["stats", "--quiet"], FAKE);
    let vectors = stats
        .lines()
        .find(|l| l.starts_with("Vectors: "))
        .expect("vectors line");
    let counts = vectors
        .strip_prefix("Vectors: ")
        .and_then(|rest| rest.strip_suffix(" symbols (fake, q8, dim 16)"))
        .expect("embedded line");
    let (embedded, total) = counts.split_once('/').unwrap();
    assert_eq!(embedded, total);

    let (code, text, stderr) = scratch.run(
        &["query", "widget in the UI tree", "--explain", "--quiet"],
        FAKE,
    );
    assert_eq!(code, 0, "{stderr}");
    assert!(
        has_lines(&text, "query \"widget in the UI tree\" (hybrid)"),
        "{text}"
    );
    assert!(text.contains("dense rank: "), "{text}");

    let (code, hybrid, stderr) = scratch.json(&["query", "widget", "--json"], FAKE);
    assert_eq!(code, 0);
    assert_eq!(stderr, "", "hybrid writes nothing to stderr");
    assert_eq!(hybrid["data"]["mode"], "hybrid");
    assert!(
        hybrid["data"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.get("denseRank").is_some())
    );

    let (_, lexical, _) = scratch.json(&["query", "widget", "--no-embed", "--json"], FAKE);
    assert_eq!(lexical["data"]["mode"], "lexical");

    let (code, dense, _) = scratch.json(
        &["query", "widget", "--embed-only", "--json", "--quiet"],
        FAKE,
    );
    assert_eq!(code, 0);
    assert_eq!(dense["data"]["mode"], "dense");
    for result in dense["data"]["results"].as_array().unwrap() {
        assert!(result.get("denseRank").is_some());
        assert!(result.get("lexicalScore").is_none());
    }

    // `embed extra`: indexes, then the usage error with the envelope command `embed`.
    let (code, extra, _) = scratch.json(&["embed", "extra", "--json", "--quiet"], FAKE);
    assert_eq!(code, 2);
    assert_eq!(extra["command"], "embed");
    assert_eq!(
        extra["error"]["message"],
        "Usage: ace embed [--model name] [--device name] [--dtype name] [--batch-size N|auto] [--write-batch-size N] [--force] [--profile] [--json] [--quiet]"
    );
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
