//! Black-box tests of the `ace` binary for everything that is decided before a command runs:
//! help, usage errors, exit codes and the shape of parse-failure envelopes.

use std::process::{Command, Output};

const ORACLE_HELP: &str = include_str!("fixtures/help.txt");

fn ace(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ace"))
        .args(args)
        .env_remove("ACE_ROOT")
        .env("ACE_COMPAT", "all")
        .output()
        .expect("runs ace")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

#[test]
fn help_is_byte_equal_to_the_oracle() {
    for args in [
        &[][..],
        &["--help"],
        &["-h"],
        &["help"],
        &["--json"],
        &["--help", "--json"],
    ] {
        let output = ace(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(stdout(&output), ORACLE_HELP, "{args:?}");
        assert_eq!(stderr(&output), "", "{args:?}");
    }
}

#[test]
fn per_command_help_works_after_the_command() {
    for name in [
        "inspect", "locate", "search", "refs", "ls", "stats", "s", "i",
    ] {
        let output = ace(&[name, "--help"]);
        assert_eq!(output.status.code(), Some(0), "{name}");
        assert!(stdout(&output).contains("Options:"), "{name}");
        assert_ne!(stdout(&output), ORACLE_HELP, "{name}");
    }
}

#[test]
fn missing_value_is_a_usage_error() {
    for args in [
        &["search", "foo", "--kinds"][..],
        &["search", "foo", "--kinds", "--json=false"],
        &["inspect", "--level"],
    ] {
        let output = ace(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(
            stdout(&output).starts_with("Missing value for --"),
            "{args:?}"
        );
        assert_eq!(stderr(&output), "", "{args:?}");
    }
}

#[test]
fn unknown_flag_is_a_usage_error() {
    let output = ace(&["search", "foo", "--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stdout(&output), "Unknown flag: --bogus\n");
    assert_eq!(stderr(&output), "");
}

#[test]
fn unknown_flag_with_json_emits_an_error_envelope() {
    let output = ace(&["search", "foo", "--bogus", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let envelope = json(&output);
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["command"], "help");
    assert_eq!(envelope["data"], serde_json::Value::Null);
    assert_eq!(envelope["error"]["code"], "usage");
    assert_eq!(envelope["error"]["message"], "Unknown flag: --bogus");
    assert_eq!(envelope["warnings"], serde_json::json!([]));
    assert_eq!(envelope["suggestions"], serde_json::json!([]));
    assert_eq!(envelope["stats"], serde_json::json!({}));
    assert_eq!(envelope["schemaVersion"], 1);
    let cwd = std::env::current_dir().expect("cwd");
    assert_eq!(envelope["root"], cwd.to_string_lossy().as_ref());
    // Key order is the declared order, and the text ends with a newline.
    let text = stdout(&output);
    assert!(text.ends_with("}\n"));
    let keys: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("  \""))
        .map(|line| line.trim_start().split('"').nth(1).expect("key"))
        .collect();
    assert_eq!(
        keys,
        [
            "ok",
            "command",
            "root",
            "data",
            "error",
            "warnings",
            "suggestions",
            "stats",
            "schemaVersion"
        ]
    );
}

#[test]
fn only_the_literal_json_flag_selects_json_for_parse_failures() {
    let output = ace(&["search", "foo", "--json=true", "--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stdout(&output), "Unknown flag: --bogus\n");
}

#[test]
fn unknown_command_prints_the_message_and_the_help_text() {
    let output = ace(&["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stdout(&output),
        format!("Unknown command: frobnicate\n\n{}", ORACLE_HELP)
    );
}

#[test]
fn flags_and_arguments_a_command_does_not_use_are_usage_errors() {
    for args in [
        &["stats", "--exact"][..],
        &["refs", "x", "--max", "3"],
        &["search", "a", "b"],
        &["ls", "--level", "L1"],
    ] {
        let output = ace(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(stderr(&output), "", "{args:?}");
    }
}

/// `ACE_DEVIATION_TRACE` names a file the process appends its fired deviations to at exit (none
/// for help); an `ACE_COMPAT` entry that names no deviation is reported on stderr and ignored.
#[test]
fn deviation_trace_is_written_at_exit_and_unknown_compat_entries_warn() {
    let trace = std::env::temp_dir().join(format!("ace-cli-trace-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&trace);
    let output = Command::new(env!("CARGO_BIN_EXE_ace"))
        .arg("--help")
        .env("ACE_DEVIATION_TRACE", &trace)
        .env("ACE_COMPAT", "Q1,bogus")
        .output()
        .expect("runs ace");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), ORACLE_HELP);
    assert_eq!(
        stderr(&output),
        "[ace] ACE_COMPAT: unknown deviation \"bogus\" ignored\n"
    );
    assert_eq!(std::fs::read_to_string(&trace).expect("trace written"), "");
    let _ = std::fs::remove_file(&trace);
}
