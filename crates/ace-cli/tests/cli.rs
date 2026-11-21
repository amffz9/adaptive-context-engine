//! Black-box tests of the `ace` binary for everything that is decided before a command runs:
//! help, usage errors, exit codes and the shape of parse-failure envelopes.

mod support;

use std::process::{Command, Output};

const HELP: &str = include_str!("fixtures/help.txt");

fn ace(args: &[&str]) -> Output {
    support::parity::run(
        Command::new(env!("CARGO_BIN_EXE_ace"))
            .args(args)
            .env_remove("ACE_ROOT"),
    )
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
fn help_is_byte_equal_to_the_recorded_text() {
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
        assert_eq!(stdout(&output), HELP, "{args:?}");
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
        assert_ne!(stdout(&output), HELP, "{name}");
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

/// The usage error for `ace search foo --bogus`: the flag, then the command's synopsis.
const BOGUS: &str = "Unknown flag: --bogus\nUsage: ace search <query> [--max N] [--kinds class,method,property] [--exact] [--all] [--from path] [--in path]";

#[test]
fn unknown_flag_is_a_usage_error() {
    let output = ace(&["search", "foo", "--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(stdout(&output), format!("{BOGUS}\n"));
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
    assert_eq!(envelope["error"]["message"], BOGUS);
    assert_eq!(envelope["warnings"], serde_json::json!([]));
    assert_eq!(envelope["suggestions"], serde_json::json!([]));
    assert_eq!(envelope["stats"], serde_json::json!({}));
    assert_eq!(envelope["schemaVersion"], 1);
    #[expect(
        clippy::disallowed_methods,
        reason = "compares with the test's own directory"
    )]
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
    assert_eq!(stdout(&output), format!("{BOGUS}\n"));
}

#[test]
fn unknown_command_prints_the_message_and_the_help_text() {
    let output = ace(&["frobnicate"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stdout(&output),
        format!("Unknown command: frobnicate\n\n{}", HELP)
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

/// A scratch project with an isolated cache directory.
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

    /// `ace --root <root> <args>`.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .arg("--root")
            .arg(self.dir.join("root"))
            .args(args)
            .env_remove("ACE_ROOT")
            .env("ACE_INDEX_DIR", self.dir.join("cache"));
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        support::parity::run(&mut self.command(args))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// `--max` must be a positive integer for every command, and `--max=` is the same usage error.
#[test]
fn max_must_be_a_positive_integer() {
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
        let fixed = project.run(&quiet);
        assert_eq!(fixed.status.code(), Some(2), "{args:?}");
        // A command's usage error is printed on stdout.
        assert_eq!(
            stdout(&fixed),
            format!("Invalid --max value: {message}\n"),
            "{args:?}"
        );
        let mut json_args = quiet.clone();
        json_args.push("--json");
        let envelope = json(&project.run(&json_args));
        assert_eq!(envelope["error"]["code"], "usage", "{args:?}");
        assert_eq!(
            envelope["error"]["message"],
            format!("Invalid --max value: {message}"),
            "{args:?}"
        );
    }
    // A valid `--max` is accepted.
    for args in [
        &["--quiet", "search", "capture", "--max", "2"][..],
        &["--quiet", "query", "capture", "--max", "3"],
        &["--quiet", "locate", "cap", "--max", " 1 "],
    ] {
        assert_eq!(project.run(args).status.code(), Some(0), "{args:?}");
    }
    assert_eq!(
        stdout(&project.run(&["--quiet", "search", "capture", "--max", "2"]))
            .lines()
            // Result heads only: not signature lines, nor the `C2` "(N more ...)" line.
            .filter(|line| !line.starts_with(' ') && !line.starts_with('('))
            .count(),
        2
    );
}

/// `--kind a,b` is split like `--kinds a,b`.
#[test]
fn kind_is_split_on_commas() {
    let project = Project::new("a16");
    let kinds = project.run(&["--quiet", "search", "capture", "--kinds", "function,class"]);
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
        let fixed = project.run(args);
        assert_eq!(fixed.status.code(), Some(0), "{args:?}");
        assert_eq!(stdout(&fixed), text, "{args:?}");
    }
}

/// A search for a full identifier that names a symbol exactly returns that symbol (and its
/// near-ties), not the token matches on `command` and `envelope`; `--all` restores the full list.
#[test]
fn search_trims_to_exact_name_hits() {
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
    let all = project.run(&["--quiet", "search", "CommandEnvelope", "--all", "--json"]);
    let all = json(&all);
    let full = all["data"]["results"].as_array().expect("results").len();
    assert!(full > 1, "the fixture must have weak matches: {all}");
    assert!(all["stats"].get("trimmed").is_none());

    let trimmed = json(&project.run(&["--quiet", "search", "CommandEnvelope", "--json"]));
    let results = trimmed["data"]["results"].as_array().expect("results");
    assert_eq!(results.len(), 1, "{trimmed}");
    assert_eq!(results[0]["name"], "CommandEnvelope");
    assert_eq!(trimmed["stats"]["trimmed"], full - 1);
    assert_eq!(trimmed["stats"]["resultCount"], 1);

    let text = stdout(&project.run(&["--quiet", "search", "CommandEnvelope"]));
    assert!(text.ends_with(&format!(
        "({} weaker matches hidden because the name matched exactly; --all shows them)
",
        full - 1
    )));

    // A query with no exact hit is untouched, with or without the flag.
    let partial = project.run(&["--quiet", "search", "command"]);
    let partial_all = project.run(&["--quiet", "search", "command", "--all"]);
    assert_eq!(stdout(&partial), stdout(&partial_all));
}

/// A natural-language query of four words, of which a file only has one, is answered with that
/// file after the files that cover more words. `scanBottomRows` holds `bottom` inside a camelCase
/// name the full-text index cannot split (the file is seeded by token-in-name), and one token is
/// below the three-word coverage gate (kept as backfill).
#[test]
fn query_backfills_below_the_coverage_gate_and_seeds_camel_case_names() {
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
    let files = || -> Vec<String> {
        let mut args = vec!["--quiet"];
        args.extend_from_slice(&query);
        let value = json(&project.run(&args));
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
    assert_eq!(files(), ["src/scan.ts", "src/other.ts"]);
}

/// The words inside a function body (and in text no symbol owns) are searchable; an edit
/// replaces them.
#[test]
fn query_finds_words_in_bodies_and_follows_edits() {
    let project = Project::new("x4");
    let source = project.dir.join("root/src/work.ts");
    std::fs::write(
        &source,
        "export function runJob(): number {\n  const quokkaTotal = 1;\n  return quokkaTotal;\n}\nconsole.log(\"zebrafish\");\n",
    )
    .expect("writes the source");
    let files = |word: &str| -> Vec<String> {
        let value = json(&project.run(&["--quiet", "query", word, "--json"]));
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
    // Neither word is in a name, signature or doc: one is split out of `quokkaTotal` in the
    // function body, the other is in a line no symbol owns.
    assert_eq!(files("quokka"), ["src/work.ts"]);
    assert_eq!(files("zebrafish"), ["src/work.ts"]);
    let value = json(&project.run(&["--quiet", "query", "quokka", "--json"]));
    assert_eq!(value["data"]["results"][0]["symbol"], "runJob");
    assert_eq!(value["data"]["results"][0]["primaryReason"], "body");
    // An edit: the old words are gone and the new one is found (incremental update).
    std::fs::write(
        &source,
        "export function runJob(): number {\n  const wombatTotal = 2;\n  return wombatTotal;\n}\nconsole.log(\"zebrafish\");\n",
    )
    .expect("edits the source");
    assert!(files("quokka").is_empty());
    assert_eq!(files("wombat"), ["src/work.ts"]);
    assert_eq!(files("zebrafish"), ["src/work.ts"]);
    // Deleting the file removes its body rows.
    std::fs::remove_file(&source).expect("removes the source");
    assert!(files("wombat").is_empty());
    assert!(files("zebrafish").is_empty());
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

    let text = stdout(&project.run(&["--quiet", "ls"]));
    assert!(text.contains("README.md  (~"), "{text}");
    assert!(text.contains("tokens, no symbols)"), "{text}");
    assert!(
        !text.contains("logo.png") && !text.contains(".env"),
        "{text}"
    );

    let ls = json(&project.run(&["--quiet", "ls", "--json"]));
    let files = ls["data"]["files"].as_array().expect("files");
    let readme = files
        .iter()
        .find(|f| f["relativePath"] == "README.md")
        .expect("README");
    assert_eq!(readme["parsed"], false);
    assert_eq!(readme["symbolCount"], 0);

    let stats = json(&project.run(&["--quiet", "stats", "--json"]));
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
    let stats_text = stdout(&project.run(&["--quiet", "stats"]));
    assert!(
        stats_text.contains("Other files (no symbols): 1 files, ~"),
        "{stats_text}"
    );
}

/// Indexed relative paths, from `ls --tree --json`.
fn indexed_paths(project: &Project, extra_env: &[(&str, &std::path::Path)]) -> Vec<String> {
    let mut command = project.command(&["--quiet", "ls", "--tree", "--json"]);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = support::parity::run(&mut command);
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

/// Discovery honours `.gitignore` (nested, negations), `.git/info/exclude` and the global ignore
/// file inside a Git work tree; the built-in skips stay; the opt-outs index everything; a changed
/// ignore file is noticed on the next command.
#[test]
fn discovery_honours_ignore_files() {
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

    let fixed = indexed_paths(&project, &[]);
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

    // Both opt-outs see every discoverable file.
    let everything = indexed_paths(&project, &[("ACE_NO_GITIGNORE", std::path::Path::new("1"))]);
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
    write_at(&project, ".ace.json", "{\"respectGitignore\": false}\n");
    assert_eq!(indexed_paths(&project, &[]), everything);
    std::fs::remove_file(project.dir.join("root/.ace.json")).unwrap();
    assert_eq!(indexed_paths(&project, &[]), fixed);

    // A changed ignore file is noticed: no stale rows, no missing rows.
    write_at(
        &project,
        ".gitignore",
        "out/\n*.log\n!keep.log\n/top-only.txt\nsrc/\n",
    );
    let narrowed = indexed_paths(&project, &[]);
    assert!(
        narrowed.iter().all(|path| !path.starts_with("src/")),
        "{narrowed:?}"
    );
    write_at(&project, ".gitignore", "*.log\n");
    let widened = indexed_paths(&project, &[]);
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
}

/// `.gitignore` files only count inside a Git work tree (ripgrep's default), and the user's global
/// ignore file (`$XDG_CONFIG_HOME/git/ignore`) is read like ripgrep reads it.
#[test]
fn ignore_files_need_a_git_work_tree_and_the_global_file_applies() {
    let project = Project::new("g1-git");
    write_at(&project, ".gitignore", "*.gen.ts\n");
    write_at(&project, "src/a.gen.ts", "export const g = 1;\n");
    let outside_git = indexed_paths(&project, &[]);
    assert!(
        outside_git.iter().any(|path| path == "src/a.gen.ts"),
        "{outside_git:?}"
    );

    std::fs::create_dir_all(project.dir.join("root/.git")).expect("fake git dir");
    let in_git = indexed_paths(&project, &[]);
    assert!(
        !in_git.iter().any(|path| path == "src/a.gen.ts"),
        "{in_git:?}"
    );

    let home = project.dir.join("home");
    std::fs::create_dir_all(home.join("git")).expect("global config dir");
    std::fs::write(home.join("git/ignore"), "capture.ts\n").expect("global ignore");
    let global = indexed_paths(
        &project,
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

/// `search` and the `refs` definitions print one line per symbol.
#[test]
fn search_and_refs_print_one_line_per_symbol() {
    let project = Project::new("c1");
    let compact = stdout(&project.run(&["--quiet", "search", "captureFrame"]));
    assert_eq!(
        compact,
        "src/capture.ts:1  export function captureFrame()
"
    );
    let refs = stdout(&project.run(&["--quiet", "refs", "captureFrame"]));
    assert!(
        refs.contains(
            "Definitions:
  src/capture.ts:1  export function captureFrame()
"
        ),
        "{refs}"
    );
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
