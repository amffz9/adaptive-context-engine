//! Oracle comparison on arbitrary sources (temporary, Rust port). Each `*.json` file in the
//! directory named by `ACE_ORACLE_CASES` is `{path, source, macroRules, expected}` with `expected`
//! produced by the oracle's `dist/parser.js` `parseFile`. The test extracts every case and
//! compares the whole result as parsed JSON, with every registered deviation off (`ACE_COMPAT=all`).
//! Without the variable it does nothing.
//!
//! `ACE_ORACLE_CASES=/tmp/cases cargo test -p ace-lang --test oracle_compare -- --nocapture`

use std::collections::BTreeMap;
use std::fs;

use ace_core::deviation;
use ace_lang::extract;
use serde_json::{Value, json};

fn extension_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) => name[i + 1..].to_lowercase(),
        None => String::new(),
    }
}

fn first_difference(actual: &Value, expected: &Value) -> String {
    for key in ["symbols", "imports", "references"] {
        let a = actual[key].as_array().cloned().unwrap_or_default();
        let e = expected[key].as_array().cloned().unwrap_or_default();
        if a == e {
            continue;
        }
        for i in 0..a.len().max(e.len()) {
            if a.get(i) != e.get(i) {
                return format!(
                    "{key} ({} vs {}) [{i}]\n    expected {}\n    got      {}",
                    e.len(),
                    a.len(),
                    e.get(i).map(|v| v.to_string()).unwrap_or("-".into()),
                    a.get(i).map(|v| v.to_string()).unwrap_or("-".into())
                );
            }
        }
    }
    format!("whole value: expected {expected} got {actual}")
}

#[test]
fn oracle_cases() {
    let Ok(dir) = std::env::var("ACE_ORACLE_CASES") else {
        return;
    };
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut failures = Vec::new();
    for file in &files {
        let case: Value = serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap();
        let path = case["path"].as_str().unwrap();
        let source = case["source"].as_str().unwrap();
        let ext = extension_of(path);
        // The oracle's behaviour: every registered deviation off (`ACE_COMPAT=all`).
        let run = || deviation::scoped(deviation::ALL, || extract(&ext, source, &[]));
        let actual = match std::panic::catch_unwind(run) {
            Ok(Some(x)) => {
                json!({"symbols": x.symbols, "imports": x.imports, "references": x.references})
            }
            Ok(None) => Value::Null,
            Err(_) => json!("panicked"),
        };
        let entry = counts.entry(ext).or_default();
        entry.0 += 1;
        if actual != case["expected"] {
            entry.1 += 1;
            failures.push(format!(
                "{} ({path})\n  {}",
                file.display(),
                first_difference(&actual, &case["expected"])
            ));
        }
    }
    for (ext, (total, diffs)) in &counts {
        eprintln!("{ext}: {total} compared, {diffs} differ");
    }
    for failure in failures.iter().take(40) {
        eprintln!("{failure}");
    }
    assert!(failures.is_empty(), "{} cases differ", failures.len());
}
