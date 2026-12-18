//! Golden runner: every `tests/golden/parse/*.json` and every line of `inline_goldens.jsonl`,
//! grouped by extension so one language runs alone
//! (`cargo test -p ace-lang --test golden -- --exact golden_ts`).
//! Each golden is `{path, source, macroRules, expected}`; `expected` is the extraction output,
//! compared as parsed JSON.
//!
//! After an intended change to extraction, `ACE_BLESS=1 cargo test -p ace-lang --test golden`
//! rewrites every `expected` that differs. Review the resulting diff before committing it.

use std::fs;
use std::path::PathBuf;

use ace_lang::macros::{MacroMode, MacroRule};
use ace_lang::{extract, extract_file};
use serde_json::{Value, json};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/parse")
}

fn inline_goldens_file() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/inline_goldens.jsonl")
}

#[expect(
    clippy::disallowed_methods,
    reason = "tests take their switches from the environment"
)]
fn blessing() -> bool {
    std::env::var_os("ACE_BLESS").is_some_and(|value| !value.is_empty())
}

fn extension_of(path: &str) -> String {
    match path.rfind('.') {
        Some(i) => path[i + 1..].to_lowercase(),
        None => String::new(),
    }
}

fn macro_rules(value: &Value) -> Vec<MacroRule> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter()
        .map(|rule| MacroRule {
            name: rule["name"].as_str().unwrap().to_owned(),
            mode: match rule["mode"].as_str().unwrap() {
                "empty" => MacroMode::Empty,
                "empty-call" => MacroMode::EmptyCall,
                "identity" => MacroMode::Identity,
                other => panic!("unknown macro mode {other}"),
            },
        })
        .collect()
}

/// Extracts one golden's source.
fn extract_golden(golden: &Value) -> Result<Value, String> {
    let path = golden["path"].as_str().unwrap();
    let source = golden["source"].as_str().unwrap();
    let rules = macro_rules(&golden["macroRules"]);
    let ext = extension_of(path);
    let Ok(extraction) = std::panic::catch_unwind(|| extract_file(path, &ext, source, &rules))
    else {
        return Err("panicked".into());
    };
    Ok(match extraction {
        Some(extraction) => json!({
            "symbols": extraction.symbols,
            "imports": extraction.imports,
            "references": extraction.references,
        }),
        None => Value::Null,
    })
}

/// `Err` carries a readable difference.
fn compare(actual: &Value, expected: &Value) -> Result<(), String> {
    if actual == expected {
        return Ok(());
    }
    let mut report = String::new();
    for key in ["symbols", "imports", "references"] {
        let a = actual[key].as_array().cloned().unwrap_or_default();
        let e = expected[key].as_array().cloned().unwrap_or_default();
        if a == e {
            continue;
        }
        report.push_str(&format!("  {key}: expected {} got {}\n", e.len(), a.len()));
        let n = a.len().max(e.len());
        let mut shown = 0;
        for i in 0..n {
            if a.get(i) != e.get(i) {
                report.push_str(&format!(
                    "    [{i}] expected {}\n         got      {}\n",
                    e.get(i).map(|v| v.to_string()).unwrap_or("-".into()),
                    a.get(i).map(|v| v.to_string()).unwrap_or("-".into())
                ));
                shown += 1;
                if shown >= 4 {
                    break;
                }
            }
        }
    }
    if report.is_empty() {
        report = format!("  expected {expected}\n  got      {actual}\n");
    }
    Err(report)
}

/// Where a golden is stored.
enum Origin {
    /// A file in `tests/golden/parse/`.
    File(PathBuf),
    /// A zero-based line of `inline_goldens.jsonl`.
    Line(usize),
}

struct Golden {
    origin: Origin,
    label: String,
    value: Value,
}

fn all_goldens() -> Vec<Golden> {
    let mut files: Vec<PathBuf> = fs::read_dir(golden_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut goldens: Vec<Golden> = files
        .into_iter()
        .map(|file| Golden {
            label: file.file_name().unwrap().to_string_lossy().to_string(),
            value: serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap(),
            origin: Origin::File(file),
        })
        .collect();
    let inline = fs::read_to_string(inline_goldens_file()).unwrap();
    for (index, text) in inline.lines().enumerate() {
        goldens.push(Golden {
            origin: Origin::Line(index),
            label: format!("inline_goldens.jsonl line {}", index + 1),
            value: serde_json::from_str(text).unwrap(),
        });
    }
    goldens
}

/// Writes `actual` as the golden's `expected` (`ACE_BLESS`). Files keep their one-space indent,
/// lines stay compact.
fn bless(golden: &Golden, actual: Value) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut value = golden.value.clone();
    value["expected"] = actual;
    match &golden.origin {
        Origin::File(file) => {
            // serde_json's pretty output with its two-space indent halved.
            let text: String = serde_json::to_string_pretty(&value)
                .unwrap()
                .lines()
                .map(|line| {
                    let indent = line.len() - line.trim_start_matches(' ').len();
                    format!("{}{}\n", " ".repeat(indent / 2), &line[indent..])
                })
                .collect();
            fs::write(file, text).unwrap();
        }
        Origin::Line(index) => {
            let file = inline_goldens_file();
            let text = fs::read_to_string(&file).unwrap();
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines[*index] = value.to_string();
            fs::write(&file, lines.join("\n") + "\n").unwrap();
        }
    }
}

fn run_extensions(extensions: &[&str]) {
    let goldens: Vec<Golden> = all_goldens()
        .into_iter()
        .filter(|g| extensions.contains(&extension_of(g.value["path"].as_str().unwrap()).as_str()))
        .collect();
    assert!(!goldens.is_empty(), "no goldens for {extensions:?}");
    let mut failures = Vec::new();
    let mut blessed = 0;
    for golden in &goldens {
        let result = extract_golden(&golden.value).and_then(|actual| {
            match compare(&actual, &golden.value["expected"]) {
                Err(_) if blessing() => {
                    bless(golden, actual);
                    blessed += 1;
                    Ok(())
                }
                other => other,
            }
        });
        if let Err(report) = result {
            failures.push(format!("{}\n{report}", golden.label));
        }
    }
    eprintln!(
        "{extensions:?}: {} of {} goldens pass ({blessed} rewritten)",
        goldens.len() - failures.len(),
        goldens.len()
    );
    assert!(
        failures.is_empty(),
        "{} of {} goldens fail:\n{}",
        failures.len(),
        goldens.len(),
        failures.join("\n")
    );
}

#[test]
fn golden_raw_text() {
    run_extensions(&["sql", "yaml", "yml"]);
}

#[test]
fn golden_json() {
    run_extensions(&["json"]);
}

#[test]
fn golden_js() {
    run_extensions(&["js", "jsx", "mjs", "cjs"]);
}

#[test]
fn golden_ts() {
    run_extensions(&["ts"]);
}

#[test]
fn golden_tsx() {
    run_extensions(&["tsx"]);
}

#[test]
fn golden_cpp() {
    run_extensions(&["cpp", "cc", "cxx", "hpp", "hh", "hxx", "h"]);
}

/// `.c` (C) and `.C` (C++) share the lower-cased extension; `extract_file` reads the case.
#[test]
fn golden_c() {
    run_extensions(&["c"]);
}

#[test]
fn golden_bash() {
    run_extensions(&["sh", "bash", "zsh"]);
}

#[test]
fn golden_csharp() {
    run_extensions(&["cs"]);
}

#[test]
fn golden_css() {
    run_extensions(&["css"]);
}

#[test]
fn golden_go() {
    run_extensions(&["go"]);
}

#[test]
fn golden_html() {
    run_extensions(&["html", "htm"]);
}

#[test]
fn golden_java() {
    run_extensions(&["java"]);
}

#[test]
fn golden_kotlin() {
    run_extensions(&["kt", "kts"]);
}

#[test]
fn golden_php() {
    run_extensions(&["php", "phtml"]);
}

#[test]
fn golden_python() {
    run_extensions(&["py"]);
}

#[test]
fn golden_rust() {
    run_extensions(&["rs"]);
}

#[test]
fn golden_scss() {
    run_extensions(&["scss"]);
}

#[test]
fn golden_svelte() {
    run_extensions(&["svelte"]);
}

/// 300 parses give one result, and no usage reference for the definition's own qualified name.
#[test]
fn qualified_definition_is_deterministic() {
    let source = "void Widget::Inner::tick() {}\n";
    let first = extract("cpp", source, &[]).unwrap();
    for _ in 0..300 {
        assert_eq!(extract("cpp", source, &[]).unwrap(), first);
    }
    assert_eq!(first.symbols.len(), 1);
    assert!(first.references.is_empty(), "{:?}", first.references);
}

#[test]
fn unknown_extensions() {
    assert!(extract("c", "int x;", &[]).is_some());
    assert!(extract("txt", "int x;", &[]).is_none());
    assert!(extract("", "", &[]).is_none());
}
