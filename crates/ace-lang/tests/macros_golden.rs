//! Goldens for the macro module: `tests/golden/strip-macros` and `tests/golden/seed-macro-rules`.
//! `expected` is the oracle's output, checked with every registered deviation off (`ACE_COMPAT=all`).

use std::path::PathBuf;

use ace_core::deviation;
use ace_lang::macros::{MacroMode, MacroRule, seed_macro_rules, strip_macros};
use serde_json::Value;

fn golden_files(dir: &str) -> Vec<(String, Value)> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/golden")
        .join(dir);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
        .map(|entry| entry.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no goldens in {}", path.display());
    files
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(&file).expect("read golden");
            let value = serde_json::from_str(&text).expect("golden is JSON");
            (file.display().to_string(), value)
        })
        .collect()
}

fn rules_from(value: &Value) -> Vec<MacroRule> {
    value
        .as_array()
        .expect("rules array")
        .iter()
        .map(|rule| MacroRule {
            name: rule["name"].as_str().expect("rule name").to_string(),
            mode: match rule["mode"].as_str().expect("rule mode") {
                "empty" => MacroMode::Empty,
                "empty-call" => MacroMode::EmptyCall,
                "identity" => MacroMode::Identity,
                other => panic!("unknown mode {other}"),
            },
        })
        .collect()
}

#[test]
fn strip_macros_goldens() {
    let goldens = golden_files("strip-macros");
    assert_eq!(goldens.len(), 10);
    for (file, golden) in goldens {
        let rules = rules_from(&golden["rules"]);
        let source = golden["source"].as_str().expect("source");
        let expected = golden["expected"].as_str().expect("expected");
        let actual = deviation::scoped(deviation::ALL, || strip_macros(source, &rules));
        assert_eq!(actual, expected, "{file}");
    }
}

#[test]
fn seed_macro_rules_goldens() {
    let goldens = golden_files("seed-macro-rules");
    assert_eq!(goldens.len(), 6);
    for (file, golden) in goldens {
        let source = golden["source"].as_str().expect("source");
        let expected = rules_from(&golden["expected"]);
        let actual = deviation::scoped(deviation::ALL, || seed_macro_rules(source));
        assert_eq!(actual, expected, "{file}");
    }
}

#[test]
fn strip_blanks_astral_characters_as_two_units() {
    let rules = [MacroRule {
        name: "FOO".to_string(),
        mode: MacroMode::Empty,
    }];
    // Only blanked regions lose characters: the emoji outside the macro stays.
    assert_eq!(strip_macros("\u{1F600} FOO", &rules), "\u{1F600}    ");
    // Inside a blanked call the emoji becomes two spaces, keeping UTF-16 columns.
    let call = [MacroRule {
        name: "FOO".to_string(),
        mode: MacroMode::EmptyCall,
    }];
    assert_eq!(strip_macros("FOO(\u{1F600}) x", &call), "        x");
}
