//! `ace query` end to end on the contract's q1 fixture: the 61 recorded oracle runs of
//! `plans/rust-port/contracts/examples/query/lexical-q1.json` and 60 more recorded the same way
//! (`fixtures/query-extra.json`: unicode, stopwords, quoting, very long queries, flag
//! combinations, `--explain` text). stdout (JSON key order included), stderr and the exit code
//! must equal the oracle's (run with `ACE_COMPAT=all`).
//!
//! The fixed-mode tests at the end run one query deviation at a time (`ACE_COMPAT` = every id
//! but that one, so the index is the oracle's extraction) against hand-worked expectations from
//! `plans/rust-port/defect-fixes-design.md` section 4, and check the fire trace.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use ace_core::deviation::{self, Deviation};

const EXAMPLES: &str =
    include_str!("../../../plans/rust-port/contracts/examples/query/lexical-q1.json");
const EXTRA: &str = include_str!("fixtures/query-extra.json");
const FIXED_Q1: &str =
    include_str!("../../../plans/rust-port/contracts/examples/query/fixed-q1.json");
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
        // The engine reports the canonical root (macOS `/var` -> `/private/var`, Windows short
        // `RUNNER~1` names), which the recorded `/tmp/q1` replaces.
        let root = ace_engine::platform::canonicalize(&root).expect("canonical root");
        let fixture = Fixture { root, index };
        let output = run(&fixture, &["stats", "--quiet"]);
        assert_eq!(output.0, Some(0), "indexing the fixture: {}", output.1);
        fixture
    })
}

fn run(fixture: &Fixture, args: &[&str]) -> (Option<i32>, String, String) {
    run_with(fixture, args, "all", None)
}

/// `ace` on the fixture with `ACE_COMPAT=compat`, writing the fire trace to `trace` when given.
fn run_with(
    fixture: &Fixture,
    args: &[&str],
    compat: &str,
    trace: Option<&Path>,
) -> (Option<i32>, String, String) {
    let root = fixture.root.to_string_lossy().into_owned();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
    command
        .args(["--root", root.as_str()])
        .args(args)
        .current_dir(&fixture.root)
        .env("ACE_INDEX_DIR", &fixture.index)
        .env("ACE_NO_DAEMON", "1")
        .env_remove("ACE_ROOT")
        .env("ACE_COMPAT", compat)
        .env_remove("ACE_DEVIATION_TRACE");
    if let Some(trace) = trace {
        command.env("ACE_DEVIATION_TRACE", trace);
    }
    let output = command.output().expect("runs ace");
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
    compare_with(recorded, skip, "all")
}

/// [`compare`] with `ACE_COMPAT=compat`.
fn compare_with(recorded: &str, skip: &[&str], compat: &str) -> (usize, Vec<String>) {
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
        let (code, stdout, stderr) = run_with(fixture, &full, compat, None);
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

// ── fixed mode (registered deviations) ───────────────────────────

/// `ACE_COMPAT` that leaves only `active` on (every extraction id stays off, so the index is
/// the one the oracle comparisons use).
fn only(active: Deviation) -> String {
    deviation::ALL_DEVIATIONS
        .into_iter()
        .filter(|d| *d != active)
        .map(Deviation::id)
        .collect::<Vec<_>>()
        .join(",")
}

/// Runs `args` with only `active` on; returns exit, stdout, stderr and the fired ids.
fn run_fixed(active: Deviation, args: &[&str]) -> (Option<i32>, String, String, Vec<String>) {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let fixture = fixture();
    let trace = fixture.index.with_file_name(format!(
        "trace-{}-{}.jsonl",
        active.id(),
        COUNTER.fetch_add(1, AtomicOrdering::Relaxed)
    ));
    let _ = std::fs::remove_file(&trace);
    let (code, stdout, stderr) = run_with(fixture, args, &only(active), Some(&trace));
    let fired = std::fs::read_to_string(&trace)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line).expect("trace line");
            value["deviation"].as_str().expect("id").to_string()
        })
        .collect();
    (code, stdout, stderr, fired)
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
fn q1_symbol_name_seeds_are_added() {
    let (compared, differences) = compare_with(FIXED_Q1, &[], &only(Deviation::Q1));
    assert_eq!(compared, 2);
    assert!(differences.is_empty(), "{}", differences.join("\n\n"));
    let (_, _, _, fired) = run_fixed(Deviation::Q1, &["query", "getUsers", "--json", "--quiet"]);
    assert_eq!(fired, ["Q1"]);
    // `user`: nothing else seeds, the all-files fallback runs, Q1 adds nothing.
    let (_, _, _, fired) = run_fixed(Deviation::Q1, &["query", "user", "--json", "--quiet"]);
    assert!(fired.is_empty(), "{fired:?}");
}

#[test]
fn q2_stopword_only_queries_score_their_raw_tokens() {
    let (code, stdout, stderr, fired) =
        run_fixed(Deviation::Q2, &["query", "the", "--json", "--quiet"]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""));
    // Files 260 are skipped: their own symbols are selected.
    assert_eq!(
        brief(&stdout),
        [
            "lib/tuner.ts:scanAll 310 doc",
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
    assert_eq!(fired, ["Q2"]);

    let (code, stdout, _, _) = run_fixed(Deviation::Q2, &["query", "the", "--quiet"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        stdout,
        "lib/tuner.ts:2  function scanAll  [doc 1/1]\nsrc/util/paths.ts:2  function canonicalRoot  [doc 1/1]\n"
    );

    // No token at all: not found.
    let (code, stdout, _, fired) = run_fixed(Deviation::Q2, &["query", "!!!", "--quiet"]);
    assert_eq!(code, Some(3));
    assert_eq!(stdout, "No query results for \"!!!\".\n");
    assert_eq!(fired, ["Q2"]);
    let (code, stdout, _, _) = run_fixed(Deviation::Q2, &["query", "!!!", "--json", "--quiet"]);
    assert_eq!(code, Some(3));
    let value: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(value["error"]["code"], "not_found");

    // `$` is a semantic token already: unchanged, nothing fired.
    let (_, fixed, _, fired) = run_fixed(Deviation::Q2, &["query", "$", "--json", "--quiet"]);
    let (_, oracle, _) = run(fixture(), &["query", "$", "--json", "--quiet"]);
    assert_eq!(fixed, oracle);
    assert!(fired.is_empty(), "{fired:?}");
}

#[test]
fn q5_kinds_filter_file_results() {
    let (code, stdout, _, fired) = run_fixed(
        Deviation::Q5,
        &[
            "query", "capture", "--kinds", "function", "--json", "--quiet",
        ],
    );
    assert_eq!(code, Some(0));
    assert_eq!(
        brief(&stdout),
        ["src/services/capture.ts:captureFrame 1435 prefix"]
    );
    assert_eq!(fired, ["Q5"]);

    let (code, stdout, _, _) = run_fixed(
        Deviation::Q5,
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
    assert_eq!(brief(&stdout), ["src/services/capture.ts 1355 prefix"]);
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

    // Without `--kinds`, nothing changes and nothing fires.
    let (_, fixed, _, fired) = run_fixed(Deviation::Q5, &["query", "capture", "--json", "--quiet"]);
    let (_, oracle, _) = run(fixture(), &["query", "capture", "--json", "--quiet"]);
    assert_eq!(fixed, oracle);
    assert!(fired.is_empty(), "{fired:?}");
}

#[test]
fn q7_the_cutoff_keeps_ties() {
    let (code, stdout, _, fired) =
        run_fixed(Deviation::Q7, &["query", "root", "--json", "--quiet"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        brief(&stdout),
        [
            "src/util/paths.ts:rootA 1315 prefix",
            "src/util/paths.ts:rootB 1315 prefix",
            "src/app.ts 290 import",
            "src/services/capture.ts 290 import",
        ]
    );
    assert_eq!(fired, ["Q7"]);
    // Equal to what `--max 10` (no cutoff) lists.
    let (_, explicit, _) = run(
        fixture(),
        &["query", "root", "--max", "10", "--json", "--quiet"],
    );
    assert_eq!(brief(&explicit), brief(&stdout));
}
