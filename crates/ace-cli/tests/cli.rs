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

/// A scratch project with an isolated cache directory, for the fixed-mode argument tests.
struct Project {
    dir: std::path::PathBuf,
}

impl Project {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ace-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("root/src")).expect("creates the project");
        std::fs::write(
            dir.join("root/src/capture.ts"),
            "export function captureFrame() {}\nexport class CaptureQueue {}\nexport const captureLimit = 3;\n",
        )
        .expect("writes a source file");
        Project { dir }
    }

    /// `ace --root <root> <args>` with `ACE_COMPAT` set to `compat` (`None`: unset, every
    /// deviation active).
    fn command(&self, compat: Option<&str>, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .arg("--root")
            .arg(self.dir.join("root"))
            .args(args)
            .env_remove("ACE_ROOT")
            .env_remove("ACE_COMPAT")
            .env_remove("ACE_DEVIATION_TRACE")
            .env("ACE_INDEX_DIR", self.dir.join("cache"));
        if let Some(compat) = compat {
            command.env("ACE_COMPAT", compat);
        }
        command
    }

    fn run(&self, compat: Option<&str>, args: &[&str]) -> Output {
        self.command(compat, args).output().expect("runs ace")
    }

    /// Runs `ace --quiet <args>` with `ACE_DEVIATION_TRACE` and returns the trace text.
    fn trace(&self, compat: Option<&str>, args: &[&str]) -> (Output, String) {
        let trace = self.dir.join("trace.jsonl");
        let _ = std::fs::remove_file(&trace);
        let mut full = vec!["--quiet"];
        full.extend_from_slice(args);
        let output = self
            .command(compat, &full)
            .env("ACE_DEVIATION_TRACE", &trace)
            .output()
            .expect("runs ace");
        (output, std::fs::read_to_string(&trace).unwrap_or_default())
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Deviation `A50` (items 8, 9, 50): `--max` must be a positive integer for every command, and
/// `--max=` is the same usage error. The oracle reads `3x` as 3 and `--max=` as absent (search,
/// locate) or explicit (query).
#[test]
fn max_must_be_a_positive_integer_a50() {
    let project = Project::new("a50");
    for (args, message) in [
        (&["search", "capture", "--max", "3x"][..], "3x"),
        (&["locate", "cap", "--max", "3x"], "3x"),
        (&["query", "capture", "--max", "3x"], "3x"),
        (&["query", "capture", "--max="], ""),
        (&["search", "capture", "--max="], ""),
        (&["locate", "cap", "--max", "3", "--max="], ""),
        (&["search", "capture", "--max", "+2"], "+2"),
    ] {
        let mut quiet = vec!["--quiet"];
        quiet.extend_from_slice(args);
        let fixed = project.run(None, &quiet);
        assert_eq!(fixed.status.code(), Some(2), "{args:?}");
        // A command's usage error is printed on stdout, like the oracle's.
        assert_eq!(
            stdout(&fixed),
            format!("Invalid --max value: {message}\n"),
            "{args:?}"
        );
        let mut json_args = quiet.clone();
        json_args.push("--json");
        let envelope = json(&project.run(None, &json_args));
        assert_eq!(envelope["error"]["code"], "usage", "{args:?}");
        assert_eq!(
            envelope["error"]["message"],
            format!("Invalid --max value: {message}"),
            "{args:?}"
        );
        // The oracle accepts every one of them; `ACE_COMPAT=A50` restores it.
        for compat in ["all", "A50"] {
            let oracle = project.run(Some(compat), &quiet);
            assert_eq!(oracle.status.code(), Some(0), "{compat} {args:?}");
        }
    }
    // A valid `--max` is unchanged, and still disables the query cutoff.
    for args in [
        &["--quiet", "search", "capture", "--max", "2"][..],
        &["--quiet", "query", "capture", "--max", "3"],
        &["--quiet", "locate", "cap", "--max", " 1 "],
    ] {
        let fixed = project.run(None, args);
        let oracle = project.run(Some("all"), args);
        assert_eq!(fixed.status.code(), Some(0), "{args:?}");
        assert_eq!(stdout(&fixed), stdout(&oracle), "{args:?}");
    }
    assert_eq!(
        stdout(&project.run(None, &["--quiet", "search", "capture", "--max", "2"]))
            .lines()
            .filter(|line| !line.starts_with(' '))
            .count(),
        2
    );
    // Fire point: only where the oracle would have accepted the value.
    let (output, trace) = project.trace(None, &["search", "capture", "--max", "3x"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(trace, "{\"deviation\":\"A50\",\"path\":\"-\"}\n");
    let (output, trace) = project.trace(None, &["search", "capture", "--max", "abc"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(trace, "");
    let (_, trace) = project.trace(Some("all"), &["search", "capture", "--max", "3x"]);
    assert_eq!(trace, "");
}

/// Deviation `A16` (item 16): `--kind a,b` is split like `--kinds a,b`. The oracle reads it as
/// one invalid kind.
#[test]
fn kind_is_split_on_commas_a16() {
    let project = Project::new("a16");
    let kinds = project.run(
        None,
        &["--quiet", "search", "capture", "--kinds", "function,class"],
    );
    assert_eq!(kinds.status.code(), Some(0));
    let text = stdout(&kinds);
    assert!(text.contains("captureFrame"), "{text}");
    assert!(text.contains("CaptureQueue"), "{text}");
    assert!(!text.contains("captureLimit"), "{text}");
    for args in [
        &["--quiet", "search", "capture", "--kind", "function,class"][..],
        &[
            "--quiet",
            "search",
            "capture",
            "--kind",
            " Function , class ",
        ],
    ] {
        let fixed = project.run(None, args);
        assert_eq!(fixed.status.code(), Some(0), "{args:?}");
        assert_eq!(stdout(&fixed), text, "{args:?}");
    }
    for compat in ["all", "A16"] {
        let oracle = project.run(
            Some(compat),
            &["--quiet", "search", "capture", "--kind", "function,class"],
        );
        assert_eq!(oracle.status.code(), Some(2), "{compat}");
        assert!(
            stdout(&oracle).starts_with("Invalid --kinds value: function,class. Valid kinds: "),
            "{compat}: {}",
            stdout(&oracle)
        );
    }
    let (_, trace) = project.trace(None, &["search", "capture", "--kind", "function,class"]);
    assert_eq!(trace, "{\"deviation\":\"A16\",\"path\":\"-\"}\n");
    let (_, trace) = project.trace(None, &["search", "capture", "--kind", "function"]);
    assert_eq!(trace, "");
}
