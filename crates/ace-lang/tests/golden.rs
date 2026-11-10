//! Golden runner: every `tests/golden/parse/*.json` in the slice, grouped by extension so one
//! language runs alone (`cargo test -p ace-lang --test golden -- --exact golden_ts`).
//! Each golden is `{path, source, macroRules, expected}`; `expected` is compared as parsed JSON.

use std::fs;
use std::path::PathBuf;

use ace_lang::extract;
use ace_lang::macros::{MacroMode, MacroRule};
use serde_json::{Value, json};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/parse")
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

/// Runs one golden; `Err` carries a readable difference.
fn run_one(file: &PathBuf) -> Result<(), String> {
    let golden: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
    let path = golden["path"].as_str().unwrap();
    let source = golden["source"].as_str().unwrap();
    let rules = macro_rules(&golden["macroRules"]);
    let ext = extension_of(path);
    let actual = match std::panic::catch_unwind(|| extract(&ext, source, &rules)) {
        Ok(Some(extraction)) => json!({
            "symbols": extraction.symbols,
            "imports": extraction.imports,
            "references": extraction.references,
        }),
        Ok(None) => Value::Null,
        Err(_) => return Err("panicked".into()),
    };
    let expected = &golden["expected"];
    if &actual == expected {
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
    Err(report)
}

fn run_extensions(extensions: &[&str]) {
    let mut files: Vec<PathBuf> = fs::read_dir(golden_dir())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            extensions
                .iter()
                .any(|ext| name.starts_with(&format!("{ext}-")) && name.ends_with(".json"))
        })
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no goldens for {extensions:?}");
    let mut failures = Vec::new();
    for file in &files {
        if let Err(report) = run_one(file) {
            failures.push(format!(
                "{}\n{}",
                file.file_name().unwrap().to_string_lossy(),
                report
            ));
        }
    }
    eprintln!(
        "{extensions:?}: {} of {} goldens pass",
        files.len() - failures.len(),
        files.len()
    );
    assert!(
        failures.is_empty(),
        "{} of {} goldens fail:\n{}",
        failures.len(),
        files.len(),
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

/// The oracle was nondeterministic on this input before `2918c82`; 300 parses give one result
/// and no usage reference for the definition's own qualified name.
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
    assert!(extract("c", "int x;", &[]).is_none());
    assert!(extract("py", "x = 1", &[]).is_none());
    assert!(extract("", "", &[]).is_none());
}
