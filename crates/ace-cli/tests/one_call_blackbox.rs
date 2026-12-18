//! What used to take several `ace` calls, in one: `inspect` of several files and of paths read
//! from stdin (`ace inspect -`), and `grep --count` / `--compact`. Every test here runs again
//! through a daemon ([`parity_through_the_daemon`]).

mod support;

use serde_json::Value;
use std::process::{Command, Stdio};
use support::{Out, Scratch};

fn project(name: &str) -> Scratch {
    Scratch::with_files(
        name,
        &[
            (
                "src/a.ts",
                "export function alpha(x: number) {\n  return beta(x) + 1; // TODO alpha\n}\n",
            ),
            (
                "src/b.ts",
                "export function beta(y: number) {\n  return y * 2; // TODO beta\n}\nexport const gamma = 3; // TODO gamma\n",
            ),
            ("src/c.py", "def gamma():\n    return 1  # TODO c\n"),
            ("notes.txt", "TODO plain\n"),
        ],
    )
}

/// `ace <args>` from the root with `stdin` as its standard input.
fn ace_stdin(scratch: &Scratch, args: &[&str], stdin: &str) -> Out {
    let input = scratch.base.join("stdin.txt");
    std::fs::write(&input, stdin).expect("write stdin");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
    command
        .args(args)
        .current_dir(&scratch.root)
        .env("ACE_INDEX_DIR", &scratch.index)
        .env("ACE_NO_DAEMON", "1")
        .env_remove("ACE_ROOT")
        .env_remove("ACE_PROGRESS_INTERVAL_MS")
        .env_remove("ACE_TRACE_STAGES")
        .stdin(Stdio::from(
            std::fs::File::open(&input).expect("open stdin"),
        ));
    let output = support::parity::run(&mut command);
    Out {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn paths(envelope: &Value) -> Vec<String> {
    envelope["data"]["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|entry| entry["path"].as_str().expect("path").to_string())
        .collect()
}

#[test]
fn inspect_of_several_files_prints_each_in_the_order_given() {
    let scratch = project("inspect-many");
    let single_b = scratch.ace(&["inspect", "src/b.ts", "--level", "L0", "--quiet"]);
    let single_a = scratch.ace(&["inspect", "src/a.ts", "--level", "L0", "--quiet"]);
    let many = scratch.ace(&[
        "inspect", "src/b.ts", "src/a.ts", "src/b.ts", "--level", "L0", "--quiet",
    ]);
    assert_eq!(many.code, Some(0), "{}", many.both());
    // Each file's block is what a one-file call prints; a repeated path is shown once.
    assert_eq!(
        many.stdout,
        format!("{}---\n{}", single_b.stdout, single_a.stdout)
    );

    let json = scratch.ace(&[
        "inspect", "src/b.ts", "src/a.ts", "--symbol", "beta", "--level", "L2", "--json", "--quiet",
    ]);
    assert_eq!(json.code, Some(0), "{}", json.both());
    let envelope = json.json();
    assert_eq!(paths(&envelope), ["src/b.ts", "src/a.ts"]);
    assert_eq!(envelope["data"]["level"], "L2");
    assert_eq!(envelope["data"]["symbols"], serde_json::json!(["beta"]));
    assert_eq!(envelope["data"]["omitted"], serde_json::json!([]));
    let one = scratch
        .ace(&[
            "inspect", "src/b.ts", "--symbol", "beta", "--level", "L2", "--json", "--quiet",
        ])
        .json();
    // A file's entry holds what a one-file call returns as its data and stats.
    assert_eq!(envelope["data"]["files"][0]["data"], one["data"]);
    assert_eq!(envelope["data"]["files"][0]["stats"], one["stats"]);
    let stats = &envelope["stats"];
    assert_eq!(stats["files"], 2);
    assert_eq!(stats["inspected"], 2);
    assert_eq!(stats["errors"], 0);
    assert_eq!(stats["omitted"], 0);
}

#[test]
fn a_file_that_fails_gets_its_own_error_and_the_others_still_print() {
    let scratch = project("inspect-many-errors");
    let out = scratch.ace(&[
        "inspect",
        "src/a.ts",
        "missing.ts",
        "notes.txt",
        "src/c.py",
        "--level",
        "L0",
        "--quiet",
    ]);
    // Exit 0: at least one file was shown.
    assert_eq!(out.code, Some(0), "{}", out.both());
    let blocks: Vec<&str> = out.stdout.split("\n---\n").collect();
    assert_eq!(blocks.len(), 4, "{}", out.stdout);
    assert!(blocks[0].starts_with("src/a.ts  (~"), "{}", blocks[0]);
    assert!(
        blocks[1].starts_with("missing.ts: File not found: "),
        "{}",
        blocks[1]
    );
    assert!(
        blocks[2].starts_with("notes.txt: Unsupported file type: "),
        "{}",
        blocks[2]
    );
    assert!(blocks[3].starts_with("src/c.py  (~"), "{}", blocks[3]);

    let envelope = scratch
        .ace(&[
            "inspect",
            "src/a.ts",
            "missing.ts",
            "notes.txt",
            "--json",
            "--quiet",
        ])
        .json();
    assert_eq!(envelope["ok"], true);
    assert_eq!(paths(&envelope), ["src/a.ts", "missing.ts", "notes.txt"]);
    let files = &envelope["data"]["files"];
    assert_eq!(files[1]["error"]["code"], "not_found");
    assert_eq!(files[2]["error"]["code"], "unsupported");
    assert!(files[1].get("data").is_none());
    assert_eq!(envelope["stats"]["inspected"], 1);
    assert_eq!(envelope["stats"]["errors"], 2);
}

#[test]
fn inspect_fails_only_when_no_file_could_be_shown() {
    let scratch = project("inspect-many-none");
    let out = scratch.ace(&["inspect", "missing.ts", "notes.txt", "--quiet"]);
    // The first file's error decides the exit code (3, not found); every file is named.
    assert_eq!(out.code, Some(3), "{}", out.both());
    let lines = out.lines();
    assert_eq!(lines.len(), 2, "{}", out.stdout);
    assert!(lines[0].starts_with("missing.ts: File not found: "));
    assert!(lines[1].starts_with("notes.txt: Unsupported file type: "));

    let json = scratch.ace(&["inspect", "missing.ts", "notes.txt", "--json", "--quiet"]);
    assert_eq!(json.code, Some(3));
    let envelope = json.json();
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "not_found");

    // Flags are checked once, before any file.
    let bad = scratch.ace(&[
        "inspect", "src/a.ts", "src/b.ts", "--level", "L9", "--quiet",
    ]);
    assert_eq!(bad.code, Some(2));
    assert!(bad.stdout.starts_with("Invalid --level value: L9."));
    let flag = scratch.ace(&["inspect", "src/a.ts", "-w", "--quiet"]);
    assert_eq!(flag.code, Some(2));
    assert!(
        flag.stdout
            .starts_with("Unknown flag for \"ace inspect\": -w")
    );
}

#[test]
fn several_files_stop_at_the_output_limit_and_say_what_was_left_out() {
    // Each file is about 3,000 tokens at L3, so the limit (8,000) is reached on the third.
    let body: String = (0..200)
        .map(|n| format!("export const value{n:03} = \"{n:032}\";\n"))
        .collect();
    let scratch = Scratch::with_files(
        "inspect-many-limit",
        &[
            ("big1.ts", &body),
            ("big2.ts", &body),
            ("big3.ts", &body),
            ("big4.ts", &body),
        ],
    );
    let out = scratch.ace(&[
        "inspect", "big1.ts", "big2.ts", "big3.ts", "big4.ts", "--level", "L3", "--quiet",
    ]);
    assert_eq!(out.code, Some(0), "{}", out.both());
    let last = out.lines().last().copied().unwrap_or_default();
    assert!(
        last.starts_with(
            "(2 more file(s) not inspected, output limit of ~8000 tokens reached: big3.ts, big4.ts."
        ),
        "{last}"
    );
    assert_eq!(out.stdout.matches("\n---\n").count(), 1);

    let envelope = scratch
        .ace(&[
            "inspect", "big1.ts", "big2.ts", "big3.ts", "big4.ts", "--level", "L3", "--json",
            "--quiet",
        ])
        .json();
    assert_eq!(paths(&envelope), ["big1.ts", "big2.ts"]);
    assert_eq!(
        envelope["data"]["omitted"],
        serde_json::json!(["big3.ts", "big4.ts"])
    );
    assert_eq!(envelope["stats"]["omitted"], 2);
    assert_eq!(envelope["stats"]["budgetTokens"], 8000);
    assert!(
        envelope["stats"]["returnedTokens"]
            .as_u64()
            .expect("tokens")
            <= 8000
    );

    // The first file is always shown, however large.
    let alone = scratch.ace(&["inspect", "big1.ts", "big2.ts", "--level", "L3", "--quiet"]);
    assert_eq!(alone.code, Some(0));
    let huge: String = std::iter::repeat_n(body.as_str(), 4).collect();
    scratch.write("huge.ts", &huge);
    let omitted = scratch
        .ace(&[
            "inspect",
            "huge.ts",
            "missing.ts",
            "--level",
            "L3",
            "--json",
            "--quiet",
        ])
        .json();
    assert_eq!(omitted["stats"]["inspected"], 1);
    assert_eq!(omitted["stats"]["errors"], 0);
    assert_eq!(
        omitted["data"]["omitted"],
        serde_json::json!(["missing.ts"])
    );
    let first = scratch.ace(&["inspect", "huge.ts", "big1.ts", "--level", "L3", "--quiet"]);
    assert_eq!(first.code, Some(0));
    assert!(first.stdout.starts_with("huge.ts  (~"));
    assert!(
        first
            .stdout
            .contains("not inspected, output limit of ~8000 tokens reached: big1.ts.")
    );
}

#[test]
fn inspect_dash_reads_the_paths_from_stdin() {
    let scratch = project("inspect-stdin");
    let given = scratch.ace(&[
        "inspect",
        "src/b.ts",
        "src/a.ts",
        "missing.ts",
        "--level",
        "L0",
        "--quiet",
    ]);
    // A plain list, `locate`'s closing note, `search`-style `path:line  text` lines, indented
    // lines and CRLF.
    let piped = ace_stdin(
        &scratch,
        &["inspect", "-", "--level", "L0", "--quiet"],
        "src/b.ts\r\n\nsrc/a.ts:1  export function alpha(x: number)\n  2: return beta(x)\n(2 more; --max N shows more)\nmissing.ts\n",
    );
    assert_eq!(piped.code, given.code, "{}", piped.both());
    assert_eq!(piped.stdout, given.stdout);

    // `-` among other files takes the place where it stands.
    let mixed = ace_stdin(
        &scratch,
        &[
            "inspect", "src/a.ts", "-", "--level", "L0", "--json", "--quiet",
        ],
        "src/c.py\n",
    );
    assert_eq!(paths(&mixed.json()), ["src/a.ts", "src/c.py"]);

    // One path on stdin is a one-file call.
    let one = ace_stdin(
        &scratch,
        &["inspect", "-", "--json", "--quiet"],
        "src/a.ts\n",
    );
    let direct = scratch.ace(&["inspect", "src/a.ts", "--json", "--quiet"]);
    assert_eq!(one.stdout, direct.stdout);

    let empty = ace_stdin(&scratch, &["inspect", "-", "--quiet"], "\n");
    assert_eq!(empty.code, Some(2));
    assert!(
        empty.stdout.starts_with("No file paths on stdin"),
        "{}",
        empty.stdout
    );
}

#[test]
fn grep_count_prints_one_line_per_file() {
    let scratch = project("grep-count");
    let out = scratch.ace(&["grep", "TODO", "--count", "--quiet"]);
    assert_eq!(out.code, Some(0), "{}", out.both());
    assert_eq!(
        out.stdout,
        "notes.txt:1\nsrc/a.ts:1\nsrc/b.ts:2\nsrc/c.py:1\n(5 matches in 4 files)\n"
    );
    // `-c` is `--count`; `--max` caps the files listed; `--in` still filters.
    let capped = scratch.ace(&["grep", "TODO", "-c", "--max", "2", "--quiet"]);
    assert_eq!(
        capped.stdout,
        "notes.txt:1\nsrc/a.ts:1\n(2 more files; 5 matches in 4 files in all; --max N shows more)\n"
    );
    let within = scratch.ace(&["grep", "TODO", "-c", "--in", "*.ts", "--quiet"]);
    assert_eq!(
        within.stdout,
        "src/a.ts:1\nsrc/b.ts:2\n(3 matches in 2 files)\n(2 more matches outside --in)\n"
    );

    let envelope = scratch
        .ace(&["grep", "TODO", "--count", "--json", "--quiet"])
        .json();
    assert_eq!(envelope["data"]["mode"], "count");
    assert_eq!(
        envelope["data"]["results"][2],
        serde_json::json!({"file": "src/b.ts", "count": 2})
    );
    assert_eq!(envelope["stats"]["total"], 5);
    assert_eq!(envelope["stats"]["files"], 4);
    assert_eq!(envelope["stats"]["resultCount"], 4);
}

#[test]
fn grep_compact_prints_one_line_per_match_without_definitions() {
    let scratch = project("grep-compact");
    let out = scratch.ace(&["grep", "TODO", "--compact", "--in", "src", "--quiet"]);
    assert_eq!(out.code, Some(0), "{}", out.both());
    assert_eq!(
        out.stdout,
        "src/a.ts\n  2: return beta(x) + 1; // TODO alpha\n\
         src/b.ts\n  2: return y * 2; // TODO beta\n  4: export const gamma = 3; // TODO gamma\n\
         src/c.py\n  2: return 1 # TODO c\n\
         (1 more matches outside --in)\n"
    );
    let context = scratch.ace(&["grep", "TODO beta", "--compact", "-C", "1", "--quiet"]);
    assert_eq!(
        context.stdout,
        "src/b.ts\n  1- export function beta(y: number) {\n  2: return y * 2; // TODO beta\n  3- }\n"
    );

    // JSON keeps the default's result shape, without the symbol keys.
    let compact = scratch
        .ace(&["grep", "TODO alpha", "--compact", "--json", "--quiet"])
        .json();
    let blocks = scratch
        .ace(&["grep", "TODO alpha", "--json", "--quiet"])
        .json();
    assert_eq!(compact["data"]["mode"], "compact");
    assert!(blocks["data"].get("mode").is_none());
    assert_eq!(
        compact["data"]["results"][0],
        serde_json::json!({"file": "src/a.ts", "line": 2, "text": "return beta(x) + 1; // TODO alpha"})
    );
    assert_eq!(blocks["data"]["results"][0]["symbol"], "alpha");
    assert_eq!(compact["stats"], blocks["stats"]);

    // Compact output pipes into `inspect -`: its file lines are the paths.
    let piped = ace_stdin(
        &scratch,
        &["inspect", "-", "--level", "L0", "--quiet"],
        &out.stdout,
    );
    let given = scratch.ace(&[
        "inspect", "src/a.ts", "src/b.ts", "src/c.py", "--level", "L0", "--quiet",
    ]);
    assert_eq!(piped.stdout, given.stdout);
}

#[test]
fn grep_modes_reject_what_they_cannot_show() {
    let scratch = project("grep-modes-usage");
    let both = scratch.ace(&["grep", "TODO", "--count", "--compact", "--quiet"]);
    assert_eq!(both.code, Some(2));
    assert!(
        both.stdout
            .starts_with("--count and --compact cannot be combined")
    );
    let context = scratch.ace(&["grep", "TODO", "--count", "-C", "2", "--quiet"]);
    assert_eq!(context.code, Some(2));
    assert!(context.stdout.starts_with("--count prints no lines"));
    let none = scratch.ace(&["grep", "nothing here", "--count", "--quiet"]);
    assert_eq!(none.code, Some(3));
    assert_eq!(none.stdout, "No lines matching \"nothing here\" found.\n");
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
