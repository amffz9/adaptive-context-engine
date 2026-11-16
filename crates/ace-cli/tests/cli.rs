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
        let oracle = project.run(Some("A50"), args);
        assert_eq!(fixed.status.code(), Some(0), "{args:?}");
        assert_eq!(stdout(&fixed), stdout(&oracle), "{args:?}");
    }
    assert_eq!(
        stdout(&project.run(None, &["--quiet", "search", "capture", "--max", "2"]))
            .lines()
            // Result heads only: not signature lines, nor the `C2` "(N more ...)" line.
            .filter(|line| !line.starts_with(' ') && !line.starts_with('('))
            .count(),
        2
    );
    // Fire point: only where the oracle would have accepted the value (`C1` off: not under test).
    let (output, trace) = project.trace(Some("C1"), &["search", "capture", "--max", "3x"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(trace, "{\"deviation\":\"A50\",\"path\":\"-\"}\n");
    let (output, trace) = project.trace(Some("C1"), &["search", "capture", "--max", "abc"]);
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
    let (_, trace) = project.trace(
        Some("C1"),
        &["search", "capture", "--kind", "function,class"],
    );
    assert_eq!(trace, "{\"deviation\":\"A16\",\"path\":\"-\"}\n");
    let (_, trace) = project.trace(Some("C1"), &["search", "capture", "--kind", "function"]);
    assert_eq!(trace, "");
}

/// Deviation `S1`: a search for a full identifier that names a symbol exactly returns that symbol
/// (and its near-ties), not the token matches on `command` and `envelope`; `--all` restores the
/// full list and the oracle never trims.
#[test]
fn search_trims_to_exact_name_hits_s1() {
    let project = Project::new("s1");
    std::fs::write(
        project.dir.join("root/src/envelope.ts"),
        "export interface CommandEnvelope { ok: boolean }
         export function commandOutcome(x: CommandEnvelope): string { return ''; }
         export function maxPositionals(command: string): number { return 1; }
         export function wrap(): CommandEnvelope { return null as any; }
",
    )
    .expect("writes the source");
    let all = project.run(
        None,
        &["--quiet", "search", "CommandEnvelope", "--all", "--json"],
    );
    let all = json(&all);
    let full = all["data"]["results"].as_array().expect("results").len();
    assert!(full > 1, "the fixture must have weak matches: {all}");
    assert!(all["stats"].get("trimmed").is_none());

    let trimmed = json(&project.run(None, &["--quiet", "search", "CommandEnvelope", "--json"]));
    let results = trimmed["data"]["results"].as_array().expect("results");
    assert_eq!(results.len(), 1, "{trimmed}");
    assert_eq!(results[0]["name"], "CommandEnvelope");
    assert_eq!(trimmed["stats"]["trimmed"], full - 1);
    assert_eq!(trimmed["stats"]["resultCount"], 1);

    let text = stdout(&project.run(None, &["--quiet", "search", "CommandEnvelope"]));
    assert!(text.ends_with(&format!(
        "({} weaker matches hidden because the name matched exactly; --all shows them)
",
        full - 1
    )));

    // A query with no exact hit is untouched, with or without the flag.
    let partial = project.run(None, &["--quiet", "search", "command"]);
    let partial_all = project.run(None, &["--quiet", "search", "command", "--all"]);
    assert_eq!(stdout(&partial), stdout(&partial_all));

    // The oracle: no trimming, and `--all` is not a search flag.
    let oracle = project.run(
        Some("all"),
        &["--quiet", "search", "CommandEnvelope", "--json"],
    );
    assert_eq!(
        json(&oracle)["data"]["results"].as_array().map(Vec::len),
        Some(full)
    );
    assert!(json(&oracle)["stats"].get("trimmed").is_none());
    let rejected = project.run(
        Some("all"),
        &["--quiet", "search", "CommandEnvelope", "--all"],
    );
    assert_eq!(rejected.status.code(), Some(2));
    assert_eq!(
        stdout(&rejected).lines().next(),
        Some("Flag --all is not valid for \"ace search\"")
    );

    // Fire point: only when something was dropped (`M32` may fire while indexing).
    let fires = |args: &[&str]| project.trace(None, args).1.contains("\"S1\"");
    assert!(fires(&["search", "CommandEnvelope"]));
    assert!(!fires(&["search", "CommandEnvelope", "--all"]));
    assert!(!fires(&["search", "command"]));
}

/// Deviations `Q8` and `Q9`: a natural-language query of four words, of which a file only has
/// one, is answered with that file after the files that cover more words. `scanBottomRows` holds
/// `bottom` inside a camelCase name the full-text index cannot split (`Q9` adds the file), and one
/// token is below the three-word coverage gate (`Q8` keeps it as backfill). The oracle finds
/// nothing.
#[test]
fn query_backfills_below_the_coverage_gate_and_seeds_camel_case_names_q8_q9() {
    let project = Project::new("q8");
    std::fs::write(
        project.dir.join("root/src/scan.ts"),
        "export function scanBottomRows(): number { return 1; }
",
    )
    .expect("writes the source");
    std::fs::write(
        project.dir.join("root/src/other.ts"),
        "/** The detector. */
export function other(): number { return 2; }
",
    )
    .expect("writes the source");
    let query = [
        "query",
        "detector strips bottom analysing",
        "--max",
        "8",
        "--json",
    ];
    let files = |compat: Option<&str>| -> Vec<String> {
        let mut args = vec!["--quiet"];
        args.extend_from_slice(&query);
        let value = json(&project.run(compat, &args));
        value["data"]["results"]
            .as_array()
            .map(|results| {
                results
                    .iter()
                    .map(|r| r["file"].as_str().expect("file").to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(files(None), ["src/scan.ts", "src/other.ts"]);
    assert_eq!(files(Some("all")), Vec::<String>::new());
    // `ACE_COMPAT` lists deviations to turn off. Without `Q9` only the full-text seed's file is
    // a candidate; without `Q8` nothing reaches the three-word gate.
    // (`X4-body` is off too: the body text of `scanBottomRows` would seed the file as well.)
    assert_eq!(files(Some("Q9,X4-body")), ["src/other.ts"]);
    assert_eq!(files(Some("X4-body")), ["src/scan.ts", "src/other.ts"]);
    assert_eq!(files(Some("Q8")), Vec::<String>::new());
    for id in ["Q8", "Q9"] {
        let (_, trace) = project.trace(Some("X4-body"), &query);
        assert!(trace.contains(&format!("\"{id}\"")), "{id}: {trace}");
    }
}

/// Deviation `X4-body`: the words inside a function body (and in text no symbol owns) are
/// searchable; an edit replaces them; with the deviation off the index is the old layout and
/// finds neither; switching mode rebuilds the index in place.
#[test]
fn query_finds_words_in_bodies_and_follows_edits_x4_body() {
    let project = Project::new("x4");
    let source = project.dir.join("root/src/work.ts");
    std::fs::write(
        &source,
        "export function runJob(): number {\n  const quokkaTotal = 1;\n  return quokkaTotal;\n}\nconsole.log(\"zebrafish\");\n",
    )
    .expect("writes the source");
    let files = |compat: Option<&str>, word: &str| -> Vec<String> {
        let value = json(&project.run(compat, &["--quiet", "query", word, "--json"]));
        value["data"]["results"]
            .as_array()
            .map(|results| {
                results
                    .iter()
                    .map(|r| r["file"].as_str().expect("file").to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    // Oracle layout first: neither word is in a name, signature or doc.
    assert!(files(Some("all"), "quokka").is_empty());
    assert!(files(Some("all"), "zebrafish").is_empty());
    // The default mode rebuilds the index (a different extractor version) and finds both: the
    // word split out of `quokkaTotal` in the function body, and one from the unowned comment.
    assert_eq!(files(None, "quokka"), ["src/work.ts"]);
    assert_eq!(files(None, "zebrafish"), ["src/work.ts"]);
    let value = json(&project.run(None, &["--quiet", "query", "quokka", "--json"]));
    assert_eq!(value["data"]["results"][0]["symbol"], "runJob");
    assert_eq!(value["data"]["results"][0]["primaryReason"], "body");
    // An edit: the old words are gone and the new one is found (incremental update).
    std::fs::write(
        &source,
        "export function runJob(): number {\n  const wombatTotal = 2;\n  return wombatTotal;\n}\nconsole.log(\"zebrafish\");\n",
    )
    .expect("edits the source");
    assert!(files(None, "quokka").is_empty());
    assert_eq!(files(None, "wombat"), ["src/work.ts"]);
    assert_eq!(files(None, "zebrafish"), ["src/work.ts"]);
    // Deleting the file removes its body rows.
    std::fs::remove_file(&source).expect("removes the source");
    assert!(files(None, "wombat").is_empty());
    assert!(files(None, "zebrafish").is_empty());
    // The deviation fires when a body word produced the result.
    std::fs::write(
        &source,
        "export function runJob() {\n  return pelican;\n}\n",
    )
    .expect("writes the source");
    let (_, trace) = project.trace(None, &["query", "pelican"]);
    assert!(trace.contains("\"X4-body\""), "{trace}");
}

#[test]
fn unsupported_files_are_indexed_for_their_tokens_and_binaries_are_skipped() {
    let project = Project::new("raw");
    let root = project.dir.join("root");
    std::fs::write(
        root.join("README.md"),
        "# Notes

Some project notes.
",
    )
    .expect("writes");
    std::fs::write(
        root.join("logo.png"),
        [0x89u8, 0x50, 0x4e, 0x47, 0x00, 0x0d, 0x0a],
    )
    .expect("writes");
    std::fs::write(
        root.join(".env"),
        "API_KEY=secret
",
    )
    .expect("writes");

    let text = stdout(&project.run(None, &["--quiet", "ls"]));
    assert!(text.contains("README.md  (~"), "{text}");
    assert!(text.contains("tokens, no symbols)"), "{text}");
    assert!(
        !text.contains("logo.png") && !text.contains(".env"),
        "{text}"
    );

    let ls = json(&project.run(None, &["--quiet", "ls", "--json"]));
    let files = ls["data"]["files"].as_array().expect("files");
    let readme = files
        .iter()
        .find(|f| f["relativePath"] == "README.md")
        .expect("README");
    assert_eq!(readme["parsed"], false);
    assert_eq!(readme["symbolCount"], 0);

    let stats = json(&project.run(None, &["--quiet", "stats", "--json"]));
    let data = &stats["data"];
    assert_eq!(data["rawFiles"], 1);
    assert_eq!(
        data["parsedFiles"],
        data["indexedFiles"].as_u64().unwrap() - 1
    );
    assert!(data["rawFileTokens"].as_u64().unwrap() > 0);
    assert!(
        data["languages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["extension"] != "md"),
        "languages count parsed files only: {data}"
    );
    let stats_text = stdout(&project.run(None, &["--quiet", "stats"]));
    assert!(
        stats_text.contains("Other files (no symbols): 1 files, ~"),
        "{stats_text}"
    );
}

/// Indexed relative paths, from `ls --tree --json`.
fn indexed_paths(
    project: &Project,
    compat: Option<&str>,
    extra_env: &[(&str, &std::path::Path)],
) -> Vec<String> {
    let mut command = project.command(compat, &["--quiet", "ls", "--tree", "--json"]);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = command.output().expect("runs ace");
    let value = json(&output);
    value["data"]["files"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .map(|file| file["relativePath"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn write_at(project: &Project, relative: &str, text: &str) {
    let path = project.dir.join("root").join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).expect("creates the directory");
    std::fs::write(path, text).expect("writes");
}

/// Deviation `G1`: discovery honours `.gitignore` (nested, negations), `.git/info/exclude` and the
/// global ignore file inside a Git work tree; the built-in skips stay; opt-outs and the oracle
/// mode index everything; a changed ignore file is noticed on the next command.
#[test]
fn discovery_honours_ignore_files_g1() {
    let project = Project::new("g1");
    std::fs::create_dir_all(project.dir.join("root/.git/info")).expect("fake git dir");
    write_at(
        &project,
        ".gitignore",
        "out/\n*.log\n!keep.log\n/top-only.txt\n",
    );
    write_at(&project, ".git/info/exclude", "secret.txt\n");
    write_at(&project, "out/bundle.ts", "export const a = 1;\n");
    write_at(&project, "src/noise.log", "n\n");
    write_at(&project, "keep.log", "k\n");
    write_at(&project, "top-only.txt", "t\n");
    write_at(&project, "src/top-only.txt", "t\n");
    write_at(&project, "secret.txt", "s\n");
    write_at(&project, "pkg/.gitignore", "*.gen.ts\n!important.gen.ts\n");
    write_at(&project, "pkg/a.gen.ts", "export const g = 1;\n");
    write_at(&project, "pkg/important.gen.ts", "export const i = 1;\n");
    write_at(&project, "pkg/real.ts", "export const r = 1;\n");
    write_at(&project, "node_modules/x/index.ts", "export const n = 1;\n");

    let fixed = indexed_paths(&project, None, &[]);
    assert_eq!(
        fixed,
        [
            "keep.log",
            "pkg/important.gen.ts",
            "pkg/real.ts",
            "src/capture.ts",
            "src/top-only.txt"
        ],
        "{fixed:?}"
    );

    // The oracle and both opt-outs see every discoverable file.
    let everything = indexed_paths(&project, Some("all"), &[]);
    for expected in [
        "out/bundle.ts",
        "src/noise.log",
        "top-only.txt",
        "secret.txt",
        "pkg/a.gen.ts",
    ] {
        assert!(
            everything.iter().any(|path| path == expected),
            "{expected} in {everything:?}"
        );
    }
    assert!(
        everything
            .iter()
            .all(|path| !path.starts_with("node_modules/"))
    );
    let mut command = project.command(None, &["--quiet", "ls", "--tree", "--json"]);
    command.env("ACE_NO_GITIGNORE", "1");
    let by_env = json(&command.output().expect("runs ace"))["data"]["files"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(by_env, everything.len());
    write_at(&project, ".ace.json", "{\"respectGitignore\": false}\n");
    assert_eq!(indexed_paths(&project, None, &[]), everything);
    std::fs::remove_file(project.dir.join("root/.ace.json")).unwrap();
    assert_eq!(indexed_paths(&project, None, &[]), fixed);

    // A changed ignore file is noticed: no stale rows, no missing rows.
    write_at(
        &project,
        ".gitignore",
        "out/\n*.log\n!keep.log\n/top-only.txt\nsrc/\n",
    );
    let narrowed = indexed_paths(&project, None, &[]);
    assert!(
        narrowed.iter().all(|path| !path.starts_with("src/")),
        "{narrowed:?}"
    );
    write_at(&project, ".gitignore", "*.log\n");
    let widened = indexed_paths(&project, None, &[]);
    assert!(
        widened.iter().any(|path| path == "out/bundle.ts"),
        "{widened:?}"
    );
    assert!(
        widened.iter().any(|path| path == "src/capture.ts"),
        "{widened:?}"
    );
    assert!(
        !widened.iter().any(|path| path == "src/noise.log"),
        "{widened:?}"
    );

    // The fire point names the deviation when rules applied, and not in oracle mode.
    assert!(project.trace(None, &["stats"]).1.contains("\"G1\""));
    assert!(!project.trace(Some("all"), &["stats"]).1.contains("\"G1\""));
}

/// `.gitignore` files only count inside a Git work tree (ripgrep's default), and the user's global
/// ignore file (`$XDG_CONFIG_HOME/git/ignore`) is read like ripgrep reads it.
#[test]
fn ignore_files_need_a_git_work_tree_and_the_global_file_applies_g1() {
    let project = Project::new("g1-git");
    write_at(&project, ".gitignore", "*.gen.ts\n");
    write_at(&project, "src/a.gen.ts", "export const g = 1;\n");
    let outside_git = indexed_paths(&project, None, &[]);
    assert!(
        outside_git.iter().any(|path| path == "src/a.gen.ts"),
        "{outside_git:?}"
    );

    std::fs::create_dir_all(project.dir.join("root/.git")).expect("fake git dir");
    let in_git = indexed_paths(&project, None, &[]);
    assert!(
        !in_git.iter().any(|path| path == "src/a.gen.ts"),
        "{in_git:?}"
    );

    let home = project.dir.join("home");
    std::fs::create_dir_all(home.join("git")).expect("global config dir");
    std::fs::write(home.join("git/ignore"), "capture.ts\n").expect("global ignore");
    let global = indexed_paths(
        &project,
        None,
        &[
            ("XDG_CONFIG_HOME", home.as_path()),
            ("HOME", project.dir.as_path()),
        ],
    );
    assert!(
        !global.iter().any(|path| path == "src/capture.ts"),
        "{global:?}"
    );
}

/// Deviation `C1`: `search` and the `refs` definitions print one line per symbol; the oracle (and
/// `ACE_COMPAT=C1`) prints a kind/name line and a signature line; `--json` is the same either way.
#[test]
fn search_and_refs_print_one_line_per_symbol_c1() {
    let project = Project::new("c1");
    let compact = stdout(&project.run(None, &["--quiet", "search", "captureFrame"]));
    assert_eq!(
        compact,
        "src/capture.ts:1  export function captureFrame()
"
    );
    let oracle = stdout(&project.run(Some("C1"), &["--quiet", "search", "captureFrame"]));
    assert_eq!(
        oracle,
        "src/capture.ts:1  export function captureFrame
  function captureFrame()
"
    );
    let refs = stdout(&project.run(None, &["--quiet", "refs", "captureFrame"]));
    assert!(
        refs.contains(
            "Definitions:
  src/capture.ts:1  export function captureFrame()
"
        ),
        "{refs}"
    );
    let json_args = ["--quiet", "search", "captureFrame", "--json"];
    let fixed = json(&project.run(None, &json_args));
    let old = json(&project.run(Some("C1"), &json_args));
    assert_eq!(fixed, old);
    assert!(
        project
            .trace(None, &["search", "captureFrame"])
            .1
            .contains("\"C1\"")
    );
    assert!(
        !project
            .trace(Some("C1"), &["search", "captureFrame"])
            .1
            .contains("\"C1\"")
    );
    assert!(
        !project
            .trace(None, &["search", "captureFrame", "--json"])
            .1
            .contains("\"C1\"")
    );
}
