//! `ace query` end to end on the q1 fixture: the recorded runs in `fixtures/query-q1.json` (which
//! also holds the fixture tree) and `fixtures/query-extra.json` (unicode, stopwords, quoting,
//! very long queries, flag combinations, `--explain` text). stdout (JSON key order included),
//! stderr and the exit code must equal the recording.
//!
//! After an intended change to query output, `ACE_BLESS=1 cargo test -p ace-cli --test query`
//! re-records both files. Review the resulting diff before committing it.

mod support;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const Q1: &str = "query-q1.json";
const EXTRA: &str = "query-extra.json";
/// The root the runs are recorded with.
const RECORDED_ROOT: &str = "/tmp/q1";

fn recording(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn read_recording(name: &str) -> Value {
    let text = std::fs::read_to_string(recording(name)).expect("recording");
    serde_json::from_str(&text).expect("recording JSON")
}

struct Fixture {
    root: PathBuf,
    index: PathBuf,
}

/// Writes the fixture tree once per test process and builds its index.
fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("ace-cli-query-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("q1");
        let index = base.join("index");
        let examples = read_recording(Q1);
        for (relative, text) in examples["fixture"].as_object().expect("fixture files") {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, text.as_str().expect("text")).expect("write");
        }
        // The engine reports the canonical root (macOS `/var` -> `/private/var`, Windows short
        // `RUNNER~1` names), which the recorded `/tmp/q1` replaces.
        let root = ace_engine::platform::canonicalize(&root).expect("canonical root");
        let fixture = Fixture { root, index };
        // Whichever test gets here first builds it: its command is not that test's own.
        let output = support::parity::shared("fixture", || run(&fixture, &["stats", "--quiet"]));
        assert_eq!(output.0, Some(0), "indexing the fixture: {}", output.1);
        fixture
    })
}

fn run(fixture: &Fixture, args: &[&str]) -> (Option<i32>, String, String) {
    let root = fixture.root.to_string_lossy().into_owned();
    let output = support::parity::run(
        Command::new(env!("CARGO_BIN_EXE_ace"))
            .args(["--root", root.as_str()])
            .args(args)
            .current_dir(&fixture.root)
            .env("ACE_INDEX_DIR", &fixture.index)
            .env_remove("ACE_ROOT"),
    );
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The envelope with the root as recorded; `None` when `text` is not a JSON object.
fn normalise(text: &str, root: &Path) -> Option<Value> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object_mut()?;
    if object.get("root").and_then(Value::as_str) == Some(root.to_string_lossy().as_ref()) {
        object.insert("root".into(), Value::String(RECORDED_ROOT.into()));
    }
    Some(value)
}

/// Runs every recorded example; returns how many ran and the differences. With `ACE_BLESS` set
/// the recording is rewritten with what the binary printed and nothing differs.
#[expect(
    clippy::disallowed_methods,
    reason = "tests take their switches from the environment"
)]
fn compare(name: &str) -> (usize, Vec<String>) {
    let fixture = fixture();
    let mut spec = read_recording(name);
    let bless = std::env::var_os("ACE_BLESS").is_some_and(|value| !value.is_empty());
    let mut differences = Vec::new();
    let mut compared = 0;
    for example in spec["examples"].as_array_mut().expect("examples") {
        let id = example["id"].as_str().unwrap_or("?").to_string();
        compared += 1;
        let args: Vec<String> = example["args"]
            .as_array()
            .expect("args")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let mut full = vec!["query"];
        full.extend(args.iter().map(String::as_str));
        let (code, stdout, stderr) = run(fixture, &full);
        // JSON output is recorded as a value, text output as a string.
        let printed = normalise(&stdout, &fixture.root).unwrap_or(Value::String(stdout));
        if bless {
            example["exit"] = code.map_or(Value::Null, Value::from);
            example["stderr"] = Value::String(stderr);
            example["stdout"] = printed;
            continue;
        }
        let mut problems = Vec::new();
        if code.map(i64::from) != example["exit"].as_i64() {
            problems.push(format!("exit {code:?}, recorded {}", example["exit"]));
        }
        if stderr != example["stderr"].as_str().unwrap_or("") {
            problems.push(format!("stderr {stderr:?}"));
        }
        if printed != example["stdout"] {
            problems.push(format!(
                "stdout\n{printed}\nrecorded\n{}",
                example["stdout"]
            ));
        }
        if !problems.is_empty() {
            differences.push(format!("{id} {args:?}: {}", problems.join("; ")));
        }
    }
    if bless {
        // serde_json's pretty output with its two-space indent halved.
        let text: String = serde_json::to_string_pretty(&spec)
            .expect("serialises")
            .lines()
            .map(|line| {
                let indent = line.len() - line.trim_start_matches(' ').len();
                format!("{}{}\n", " ".repeat(indent / 2), &line[indent..])
            })
            .collect();
        std::fs::write(recording(name), text).expect("writes the recording");
    }
    (compared, differences)
}

#[test]
fn q1_runs_equal_the_recording() {
    let (compared, differences) = compare(Q1);
    assert_eq!(compared, 63);
    assert!(differences.is_empty(), "{}", differences.join("\n\n"));
}

#[test]
fn extra_runs_equal_the_recording() {
    let (compared, differences) = compare(EXTRA);
    assert_eq!(compared, 60);
    assert!(differences.is_empty(), "{}", differences.join("\n\n"));
}

#[test]
fn an_extra_positional_is_a_usage_error() {
    let (code, stdout, _) = run(fixture(), &["query", "refresh token flow", "and"]);
    assert_eq!(code, Some(2));
    assert_eq!(
        stdout.lines().next(),
        Some("Unexpected argument for \"ace query\": and")
    );
}

#[test]
fn query_alias_and_per_command_help() {
    let (code, stdout, stderr) = run(fixture(), &["q", "capture", "--no-embed", "--max", "1"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        "src/services/capture.ts:3  class CaptureService  [prefix 1/1]\n"
    );
    assert_eq!(stderr, "");
    let (code, stdout, _) = run(fixture(), &["query", "--help"]);
    assert_eq!(code, Some(0));
    assert!(
        stdout.starts_with("ace query\n\nace query <text> [--max N]"),
        "{stdout}"
    );
    assert!(stdout.contains("--no-embed forces lexical-only"));
}

/// `file[:symbol] score primaryReason` per result.
fn brief(stdout: &str) -> Vec<String> {
    let value: Value = serde_json::from_str(stdout).expect("JSON");
    value["data"]["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|r| {
            let place = match r["symbol"].as_str() {
                Some(symbol) => format!("{}:{}", r["file"].as_str().unwrap(), symbol),
                None => r["file"].as_str().unwrap().to_string(),
            };
            format!(
                "{place} {} {}",
                r["score"],
                r["primaryReason"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn q2_stopword_only_queries_score_their_raw_tokens() {
    let (code, stdout, stderr) = run(fixture(), &["query", "the", "--json", "--quiet"]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""));
    // Files 260 are skipped: their own symbols are selected.
    assert_eq!(
        brief(&stdout),
        [
            "lib/tuner.ts:scanAll 310 doc",
            "src/services/capture.ts:CaptureService 310 doc",
            "src/util/paths.ts:canonicalRoot 310 doc",
        ]
    );
    let value: Value = serde_json::from_str(&stdout).unwrap();
    let first = &value["data"]["results"][0];
    assert_eq!(
        first["reasons"],
        serde_json::json!(["doc-token", "exported"])
    );
    assert_eq!(first["matchedOn"], serde_json::json!(["doc:the"]));
    assert_eq!(first["matchedTokens"], serde_json::json!(["the"]));
    // Item 3: matched never exceeds the total.
    assert_eq!(
        (
            &first["matchedSemanticTokens"],
            &first["totalSemanticTokens"]
        ),
        (&serde_json::json!(1), &serde_json::json!(1))
    );

    let (code, stdout, _) = run(fixture(), &["query", "the", "--quiet"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        "lib/tuner.ts:2  function scanAll  [doc 1/1]\nsrc/services/capture.ts:3  class CaptureService  [doc 1/1]\nsrc/util/paths.ts:2  function canonicalRoot  [doc 1/1]\n"
    );

    // No token at all: not found.
    let (code, stdout, _) = run(fixture(), &["query", "!!!", "--quiet"]);
    assert_eq!(code, Some(3));
    assert_eq!(stdout, "No query results for \"!!!\".\n");
    let (code, stdout, _) = run(fixture(), &["query", "!!!", "--json", "--quiet"]);
    assert_eq!(code, Some(3));
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["error"]["code"], "not_found");
}

#[test]
fn q5_kinds_filter_file_results() {
    let (code, stdout, _) = run(
        fixture(),
        &[
            "query", "capture", "--kinds", "function", "--json", "--quiet",
        ],
    );
    assert_eq!(code, Some(0));
    assert_eq!(
        brief(&stdout),
        [
            "src/services/capture.ts:captureFrame 1435 prefix",
            // A function whose body mentions the word.
            "src/app.ts:main 135 body",
        ]
    );

    let (code, stdout, _) = run(
        fixture(),
        &[
            "query",
            "capture",
            "--kinds",
            "function",
            "--files-only",
            "--json",
            "--quiet",
        ],
    );
    assert_eq!(code, Some(0));
    assert_eq!(
        brief(&stdout),
        [
            "src/services/capture.ts 1355 prefix",
            "src/app.ts 55 candidate"
        ]
    );
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        value["data"]["results"][0]["reasons"],
        serde_json::json!([
            "prefix-name",
            "path-token",
            "signature-token",
            "exported",
            "symbol-derived"
        ])
    );
}

#[test]
fn q7_the_cutoff_keeps_ties() {
    let (code, stdout, _) = run(fixture(), &["query", "root", "--json", "--quiet"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        brief(&stdout),
        [
            "src/util/paths.ts:rootA 1315 prefix",
            "src/util/paths.ts:rootB 1315 prefix",
            "src/app.ts 320 import",
            "src/services/capture.ts 320 import",
        ]
    );
    // The start of what `--max 10` (no cutoff) lists; the cutoff drops only the weaker entries.
    let (_, explicit, _) = run(
        fixture(),
        &["query", "root", "--max", "10", "--json", "--quiet"],
    );
    assert!(brief(&explicit).starts_with(&brief(&stdout)));
    assert!(brief(&explicit).len() > brief(&stdout).len());
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
