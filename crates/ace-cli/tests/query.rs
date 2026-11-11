//! `ace query` end to end on the contract's q1 fixture: the 61 recorded oracle runs of
//! `plans/rust-port/contracts/examples/query/lexical-q1.json` and 60 more recorded the same way
//! (`fixtures/query-extra.json`: unicode, stopwords, quoting, very long queries, flag
//! combinations, `--explain` text). stdout (JSON key order included), stderr and the exit code
//! must equal the oracle's.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const EXAMPLES: &str =
    include_str!("../../../plans/rust-port/contracts/examples/query/lexical-q1.json");
const EXTRA: &str = include_str!("fixtures/query-extra.json");
/// The root the oracle runs were recorded with.
const RECORDED_ROOT: &str = "/tmp/q1";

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
        let examples: Value = serde_json::from_str(EXAMPLES).expect("examples JSON");
        for (relative, text) in examples["fixture"].as_object().expect("fixture files") {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, text.as_str().expect("text")).expect("write");
        }
        let fixture = Fixture { root, index };
        let output = run(&fixture, &["stats", "--quiet"]);
        assert_eq!(output.0, Some(0), "indexing the fixture: {}", output.1);
        fixture
    })
}

fn run(fixture: &Fixture, args: &[&str]) -> (Option<i32>, String, String) {
    let root = fixture.root.to_string_lossy().into_owned();
    let output = Command::new(env!("CARGO_BIN_EXE_ace"))
        .args(["--root", root.as_str()])
        .args(args)
        .current_dir(&fixture.root)
        .env("ACE_INDEX_DIR", &fixture.index)
        .env("ACE_NO_DAEMON", "1")
        .env_remove("ACE_ROOT")
        .env("ACE_COMPAT", "all")
        .output()
        .expect("runs ace");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The Rust envelope without `schemaVersion` (a registered deviation), root as recorded.
fn normalise(text: &str, root: &Path) -> Option<String> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object_mut()?;
    object.shift_remove("schemaVersion");
    if object.get("root").and_then(Value::as_str) == Some(root.to_string_lossy().as_ref()) {
        object.insert("root".into(), Value::String(RECORDED_ROOT.into()));
    }
    Some(value.to_string())
}

/// Runs every recorded example; returns the differences.
fn compare(recorded: &str, skip: &[&str]) -> (usize, Vec<String>) {
    let fixture = fixture();
    let spec: Value = serde_json::from_str(recorded).expect("recorded JSON");
    let mut differences = Vec::new();
    let mut compared = 0;
    for example in spec["examples"].as_array().expect("examples") {
        let id = example["id"].as_str().unwrap_or("?");
        if skip.contains(&id) {
            continue;
        }
        compared += 1;
        let args: Vec<&str> = example["args"]
            .as_array()
            .expect("args")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let mut full = vec!["query"];
        full.extend(&args);
        let (code, stdout, stderr) = run(fixture, &full);
        let mut problems = Vec::new();
        if code.map(i64::from) != example["exit"].as_i64() {
            problems.push(format!("exit {code:?}, oracle {}", example["exit"]));
        }
        if stderr != example["stderr"].as_str().unwrap_or("") {
            problems.push(format!("stderr {stderr:?}"));
        }
        match &example["stdout"] {
            Value::String(text) => {
                if &stdout != text {
                    problems.push(format!("text\n{stdout}\noracle\n{text}"));
                }
            }
            want => {
                let got = normalise(&stdout, &fixture.root);
                if got.as_deref() != Some(want.to_string().as_str()) {
                    problems.push(format!("json\n{got:?}\noracle\n{want}"));
                }
            }
        }
        if !problems.is_empty() {
            differences.push(format!("{id} {args:?}: {}", problems.join("; ")));
        }
    }
    (compared, differences)
}

#[test]
fn contract_examples_equal_the_oracle() {
    // Q02 passes two positionals: the oracle ignores the second, Rust rejects it (registered).
    let (compared, differences) = compare(EXAMPLES, &["Q02"]);
    assert_eq!(compared, 60);
    assert!(differences.is_empty(), "{}", differences.join("\n\n"));
}

#[test]
fn extra_cases_equal_the_oracle() {
    let (compared, differences) = compare(EXTRA, &[]);
    assert_eq!(compared, 60);
    assert!(differences.is_empty(), "{}", differences.join("\n\n"));
}

#[test]
fn an_extra_positional_is_a_usage_error() {
    let (code, stdout, _) = run(fixture(), &["query", "refresh token flow", "and"]);
    assert_eq!(code, Some(2));
    assert_eq!(stdout, "Unexpected argument for \"ace query\": and\n");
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
