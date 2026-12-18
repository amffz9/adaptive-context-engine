//! `ace reindex` and `ace cache list | prune | clear` end to end through the binary: usage
//! errors, exit codes, JSON envelopes and text output on temporary directories.

mod support;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const CACHE_USAGE: &str =
    "Usage: ace cache list | prune [--older-than <N>d] | clear [--root <path> | --all]";

/// A project root and an index base directory under a fresh temporary directory.
struct Scratch {
    base: PathBuf,
    root: PathBuf,
    index: PathBuf,
}

impl Scratch {
    fn new(files: &[(&str, &str)]) -> Scratch {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::env::temp_dir().join(format!(
            "ace-cli-maint-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        let base = ace_engine::platform::canonicalize(&base).expect("canonical base");
        let root = base.join("root");
        std::fs::create_dir_all(&root).expect("mkdir root");
        for (relative, text) in files {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, text).expect("write");
        }
        Scratch {
            index: base.join("idx"),
            base,
            root,
        }
    }

    fn two_files() -> Scratch {
        Scratch::new(&[
            ("a.ts", "export function alpha() {}\n"),
            ("b.ts", "export const beta = 1;\n"),
        ])
    }

    fn root_text(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    /// Runs `ace` in the root with `ACE_INDEX_DIR` set to the scratch index directory.
    fn run(&self, args: &[&str]) -> Output {
        self.run_with(&self.root, args, &[])
    }

    fn run_with(&self, cwd: &Path, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
        command
            .args(args)
            .current_dir(cwd)
            .env("ACE_INDEX_DIR", &self.index)
            .env("ACE_NO_DAEMON", "1")
            .env_remove("ACE_ROOT")
            .env_remove("ACE_PROGRESS_INTERVAL_MS")
            .env_remove("ACE_TRACE_STAGES");
        for (key, value) in vars {
            command.env(key, value);
        }
        let output = support::parity::run(&mut command);
        Output {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// The cache directories (16 lower-case hex names) under the index base.
    fn cache_dirs(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(&self.index) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

#[derive(Debug)]
struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", self.stdout))
    }
}

fn keys(value: &Value) -> Vec<String> {
    value.as_object().expect("object").keys().cloned().collect()
}

/// `<prefix><digits><suffix>` for every line (elapsed times vary).
fn without_digits(text: &str) -> String {
    let mut out = String::new();
    let mut in_digits = false;
    for character in text.chars() {
        if character.is_ascii_digit() {
            if !in_digits {
                out.push('#');
            }
            in_digits = true;
        } else {
            in_digits = false;
            out.push(character);
        }
    }
    out
}

/// A usage error whose first line is `message` (parse errors add the command's synopsis after it).
fn assert_usage(output: &Output, message: &str) {
    assert_eq!(output.code, Some(2), "{output:?}");
    assert!(output.stdout.ends_with('\n'), "{output:?}");
    assert_eq!(output.stdout.lines().next(), Some(message), "{output:?}");
    assert_eq!(output.stderr, "", "{output:?}");
}

fn assert_usage_envelope(output: &Output, command: &str, root: &str, message: &str) {
    assert_eq!(output.code, Some(2), "{output:?}");
    let value = output.json();
    assert_eq!(value["ok"], false);
    assert_eq!(value["command"], command);
    assert_eq!(value["root"], root);
    assert_eq!(value["data"], Value::Null);
    assert_eq!(value["error"]["code"], "usage");
    let text = value["error"]["message"].as_str().unwrap_or_default();
    assert_eq!(text.lines().next(), Some(message), "{text}");
}

// ── reindex ──────────────────────────────────────────────────────

#[test]
fn reindex_text_on_a_cold_root_prints_the_indexed_line_once() {
    let scratch = Scratch::two_files();
    let output = scratch.run(&["reindex"]);
    assert_eq!(output.code, Some(0), "{output:?}");
    assert_eq!(
        without_digits(&output.stdout),
        "Reindexed # files in #ms. Cache saved.\n"
    );
    assert!(output.stdout.starts_with("Reindexed 2 files in "));
    assert_eq!(
        without_digits(&output.stderr),
        "[ace] indexed # files (# cached) in #ms\n"
    );
    assert!(
        output
            .stderr
            .starts_with("[ace] indexed 2 files (0 cached) in ")
    );

    // Warm: still a full rebuild, nothing new to report on stderr.
    let warm = scratch.run(&["reindex"]);
    assert_eq!(warm.code, Some(0));
    assert!(warm.stdout.starts_with("Reindexed 2 files in "));
    assert_eq!(warm.stderr, "");
}

#[test]
fn reindex_counts_without_pluralisation_and_quiet_silences_stderr() {
    let scratch = Scratch::new(&[("only.js", "function one() {}\n")]);
    let output = scratch.run(&["reindex", "--quiet"]);
    assert_eq!(output.code, Some(0));
    assert!(output.stdout.starts_with("Reindexed 1 files in "));
    assert_eq!(output.stderr, "");
}

#[test]
fn reindex_json_envelope() {
    let scratch = Scratch::two_files();
    let output = scratch.run(&["reindex", "--json"]);
    assert_eq!(output.code, Some(0), "{output:?}");
    let value = output.json();
    assert_eq!(
        keys(&value),
        [
            "ok",
            "command",
            "root",
            "data",
            "warnings",
            "suggestions",
            "stats",
            "schemaVersion"
        ]
    );
    assert_eq!(value["ok"], true);
    assert_eq!(value["command"], "reindex");
    assert_eq!(value["root"], scratch.root_text());
    assert_eq!(keys(&value["data"]), ["indexed", "elapsedMs"]);
    assert_eq!(value["data"]["indexed"], 2);
    assert!(value["data"]["elapsedMs"].is_u64());
    assert_eq!(value["warnings"], serde_json::json!([]));
    assert_eq!(value["suggestions"], serde_json::json!([]));
    assert_eq!(value["stats"], serde_json::json!({}));
}

#[test]
fn reindex_of_an_empty_root_indexes_nothing() {
    let scratch = Scratch::new(&[]);
    let output = scratch.run(&["reindex", "--json"]);
    assert_eq!(output.code, Some(0), "{output:?}");
    assert_eq!(output.json()["data"]["indexed"], 0);
    assert_eq!(output.stderr, "");
}

#[test]
fn reindex_progress_follows_the_interval_with_javascript_number_rules() {
    let scratch = Scratch::two_files();
    let root = scratch.root_text();
    for interval in ["0", "0x0", "", " 0 "] {
        let _ = std::fs::remove_dir_all(&scratch.index);
        let output = scratch.run_with(
            &scratch.root,
            &["reindex"],
            &[("ACE_PROGRESS_INTERVAL_MS", interval)],
        );
        assert_eq!(output.code, Some(0));
        let lines: Vec<&str> = output.stderr.lines().collect();
        assert_eq!(
            lines[..2],
            [
                format!("[ace] indexing {root}: 0/2 files\u{2026}"),
                format!("[ace] indexing {root}: 1/2 files\u{2026}"),
            ],
            "interval {interval:?}: {output:?}"
        );
        assert_eq!(lines.len(), 3, "{output:?}");
        assert!(lines[2].starts_with("[ace] indexed 2 files (0 cached) in "));
    }
    for interval in ["abc", "Infinity", "-1"] {
        let output = scratch.run_with(
            &scratch.root,
            &["reindex"],
            &[("ACE_PROGRESS_INTERVAL_MS", interval)],
        );
        assert_eq!(output.stderr, "", "interval {interval:?}");
    }
    let quiet = scratch.run_with(
        &scratch.root,
        &["reindex", "--quiet"],
        &[("ACE_PROGRESS_INTERVAL_MS", "0")],
    );
    assert_eq!(quiet.stderr, "");
}

#[test]
fn reindex_usage_errors() {
    let scratch = Scratch::two_files();
    assert_usage(
        &scratch.run(&["reindex", "extra"]),
        "Unexpected argument for \"ace reindex\": extra",
    );
    assert_usage(
        &scratch.run(&["reindex", "--all"]),
        "Flag --all is not valid for \"ace reindex\"",
    );
    let missing = scratch.base.join("nope");
    let missing_text = missing.to_string_lossy().into_owned();
    assert_usage(
        &scratch.run(&["reindex", "--root", missing_text.as_str()]),
        &format!("--root does not exist: {missing_text}"),
    );
    let json = scratch.run(&["reindex", "extra", "--json"]);
    assert_usage_envelope(
        &json,
        "help",
        &scratch.root_text(),
        "Unexpected argument for \"ace reindex\": extra",
    );
    let json = scratch.run(&["reindex", "--json", "--root", missing_text.as_str()]);
    assert_usage_envelope(
        &json,
        "reindex",
        &scratch.root_text(),
        &format!("--root does not exist: {missing_text}"),
    );
    // Nothing was indexed by the failed runs.
    assert!(scratch.cache_dirs().is_empty());
}

#[test]
fn reindex_and_cache_have_their_own_help() {
    let scratch = Scratch::two_files();
    let reindex = scratch.run(&["reindex", "--help"]);
    assert_eq!(reindex.code, Some(0));
    assert!(reindex.stdout.starts_with(
        "ace reindex\n\nace reindex\n    Force a full reindex and save cache.\n\nOptions:\n"
    ));
    let cache = scratch.run(&["cache", "--help"]);
    assert_eq!(cache.code, Some(0));
    assert!(
        cache
            .stdout
            .starts_with("ace cache\n\nace cache list [--json]\n")
    );
    assert!(
        cache
            .stdout
            .contains("ace cache prune [--older-than <N>d]\n")
    );
    assert!(
        cache
            .stdout
            .contains("ace cache clear [--root <path> | --all]\n")
    );
    assert!(scratch.cache_dirs().is_empty());
}

#[test]
fn global_help_names_the_rust_index_files() {
    let scratch = Scratch::two_files();
    let help = scratch.run(&["--help"]);
    assert!(help.stdout.ends_with(
        "Indexes live in $XDG_CACHE_HOME/ace/indexes/<root-hash>/ace.db (default\n~/.cache/ace/indexes).\nACE_INDEX_DIR overrides the base directory. Otherwise \"indexDir\": \".\" in\n.ace.json keeps the index in <root>/.ace/ace.db.\nRelative paths are resolved from the project root. Only changed files are re-parsed.\n"
    ));
    assert!(!help.stdout.contains("index.db"));
    assert!(!help.stdout.contains("migrate"));
}

// ── cache: validation ────────────────────────────────────────────

#[test]
fn cache_usage_errors_report_command_cache_and_the_cwd() {
    let scratch = Scratch::two_files();
    let cwd = scratch.root_text();
    for args in [
        &["cache"][..],
        &["cache", "bogus"],
        &["cache", ""],
        &["cache", "list", "prune"],
    ] {
        assert_usage(&scratch.run(args), CACHE_USAGE);
    }
    let json = scratch.run(&["cache", "bogus", "--json"]);
    assert_usage_envelope(&json, "cache", &cwd, CACHE_USAGE);

    let all = "--all is only valid for cache clear, without --root";
    assert_usage(&scratch.run(&["cache", "list", "--all"]), all);
    assert_usage(&scratch.run(&["cache", "prune", "--all"]), all);
    assert_usage(
        &scratch.run(&["cache", "clear", "--all", "--root", cwd.as_str()]),
        all,
    );
    // `--all=false` is not `--all`; an empty `--root` is no root.
    assert_eq!(scratch.run(&["cache", "list", "--all=false"]).code, Some(0));
    assert_eq!(
        scratch.run(&["cache", "clear", "--all", "--root="]).code,
        Some(0)
    );

    let older = "--older-than requires a non-negative integer followed by d, for cache prune";
    for args in [
        &["cache", "list", "--older-than", "3d"][..],
        &["cache", "clear", "--older-than", "3d"],
        &["cache", "prune", "--older-than", "1.5d"],
        &["cache", "prune", "--older-than", "3"],
        &["cache", "prune", "--older-than="],
        &["cache", "prune", "--older-than", "99999999999999999d"],
    ] {
        assert_usage(&scratch.run(args), older);
    }
    let json = scratch.run(&["cache", "list", "--older-than", "3d", "--json"]);
    assert_usage_envelope(&json, "cache", &cwd, older);

    // Flags the command does not use are a parse error (envelope command `help`).
    assert_usage(
        &scratch.run(&["cache", "list", "--exact"]),
        "Flag --exact is not valid for \"ace cache\"",
    );
    assert_usage_envelope(
        &scratch.run(&["cache", "list", "--exact", "--json"]),
        "help",
        &cwd,
        "Flag --exact is not valid for \"ace cache\"",
    );
    assert_usage(
        &scratch.run(&["cache", "prune", "--older-than"]),
        "Missing value for --older-than",
    );
    // The cache command never creates the base directory.
    assert!(!scratch.index.exists());
}

#[test]
fn cache_clear_resolves_the_root_but_list_ignores_it() {
    let scratch = Scratch::two_files();
    let cwd = scratch.root_text();
    let missing = scratch.base.join("nope");
    let missing_text = missing.to_string_lossy().into_owned();
    let json = scratch.run(&["cache", "clear", "--root", missing_text.as_str(), "--json"]);
    assert_usage_envelope(
        &json,
        "cache",
        &cwd,
        &format!("--root does not exist: {missing_text}"),
    );
    let env_root = scratch.run_with(
        &scratch.root,
        &["cache", "clear"],
        &[("ACE_ROOT", missing_text.as_str())],
    );
    assert_usage(
        &env_root,
        &format!("ACE_ROOT does not exist: {missing_text}"),
    );

    for args in [
        &["cache", "list", "--root", missing_text.as_str()][..],
        &["cache", "prune", "--root", missing_text.as_str()],
    ] {
        let output = scratch.run(args);
        assert_eq!(output.code, Some(0), "{output:?}");
    }
    let listed = scratch.run_with(
        &scratch.root,
        &["cache", "list", "--json"],
        &[("ACE_ROOT", missing_text.as_str())],
    );
    assert_eq!(listed.code, Some(0));
    assert_eq!(listed.json()["root"], cwd);
}

#[test]
fn cache_clear_rejects_a_bad_index_dir_setting_with_the_resolved_root() {
    let scratch = Scratch::new(&[
        ("a.ts", "export const a = 1;\n"),
        (".ace.json", "{\"indexDir\": \"other\"}\n"),
    ]);
    let sub = scratch.root.join("sub");
    std::fs::create_dir_all(&sub).expect("mkdir");
    let root = scratch.root_text();
    let output = scratch.run_with(
        &sub,
        &["cache", "clear", "--root", root.as_str(), "--json"],
        &[],
    );
    assert_usage_envelope(
        &output,
        "cache",
        &root,
        ".ace.json: indexDir must be \".\" (repo-local mode)",
    );
}

// ── cache: actions ───────────────────────────────────────────────

#[test]
fn cache_list_text_and_json() {
    let scratch = Scratch::two_files();
    let root = scratch.root_text();
    // Missing base directory: no entries, a single newline.
    let empty = scratch.run(&["cache", "list"]);
    assert_eq!(empty.code, Some(0));
    assert_eq!(empty.stdout, "\n");
    assert_eq!(empty.stderr, "");

    assert_eq!(scratch.run(&["stats", "--quiet"]).code, Some(0));
    let dirs = scratch.cache_dirs();
    assert_eq!(dirs.len(), 1);
    let index_path = scratch.index.join(&dirs[0]).join("ace.db");
    let index_text = index_path.to_string_lossy().into_owned();

    let json = scratch.run(&["cache", "list", "--json"]);
    assert_eq!(json.code, Some(0), "{json:?}");
    let value = json.json();
    assert_eq!(value["command"], "cache");
    assert_eq!(value["root"], root);
    assert_eq!(keys(&value["data"]), ["action", "indexes", "removed"]);
    assert_eq!(value["data"]["action"], "list");
    assert_eq!(value["data"]["removed"], serde_json::json!([]));
    let entry = &value["data"]["indexes"][0];
    assert_eq!(
        keys(entry),
        [
            "root",
            "createdAt",
            "lastUsedAt",
            "indexPath",
            "sizeBytes",
            "rootExists"
        ]
    );
    assert_eq!(entry["root"], root);
    assert_eq!(entry["indexPath"], index_text);
    assert_eq!(entry["rootExists"], true);
    let size = entry["sizeBytes"].as_u64().expect("size");
    assert!(size > 0);
    let last_used = entry["lastUsedAt"]
        .as_str()
        .expect("lastUsedAt")
        .to_string();

    let text = scratch.run(&["cache", "list"]);
    assert_eq!(text.code, Some(0));
    assert_eq!(
        text.stdout,
        format!("{root}\n  {index_text}  {size} bytes  last used {last_used}  root exists\n")
    );
    // `cache` never writes root.json, indexes or creates anything.
    assert_eq!(scratch.cache_dirs(), dirs);
}

#[test]
fn cache_list_shows_missing_roots_and_extra_keys() {
    let scratch = Scratch::two_files();
    let dir = scratch.index.join("00000000000000aa");
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join("ace.db"), b"0123456789").expect("db");
    std::fs::write(
        dir.join("root.json"),
        "{\"extra\":1,\"root\":\"/gone/root\",\"createdAt\":\"c\",\"lastUsedAt\":\"garbage\"}",
    )
    .expect("root.json");
    let json = scratch.run(&["cache", "list", "--json"]);
    let entry = &json.json()["data"]["indexes"][0];
    assert_eq!(
        keys(entry),
        [
            "extra",
            "root",
            "createdAt",
            "lastUsedAt",
            "indexPath",
            "sizeBytes",
            "rootExists"
        ]
    );
    assert_eq!(entry["sizeBytes"], 10);
    assert_eq!(entry["rootExists"], false);
    let text = scratch.run(&["cache", "list"]);
    assert_eq!(
        text.stdout,
        format!(
            "/gone/root\n  {}  10 bytes  last used garbage  root missing\n",
            dir.join("ace.db").to_string_lossy()
        )
    );
}

#[test]
fn cache_clear_removes_the_current_root_only() {
    let scratch = Scratch::two_files();
    assert_eq!(scratch.run(&["stats", "--quiet"]).code, Some(0));
    let other = scratch.base.join("other");
    std::fs::create_dir_all(&other).expect("mkdir");
    std::fs::write(other.join("o.ts"), "export const o = 1;\n").expect("write");
    let other_text = other.to_string_lossy().into_owned();
    assert_eq!(
        scratch
            .run(&["stats", "--quiet", "--root", other_text.as_str()])
            .code,
        Some(0)
    );
    assert_eq!(scratch.cache_dirs().len(), 2);

    let json = scratch.run(&["cache", "clear", "--json"]);
    assert_eq!(json.code, Some(0), "{json:?}");
    let value = json.json();
    assert_eq!(value["root"], scratch.root_text());
    assert_eq!(value["data"]["action"], "clear");
    assert_eq!(value["data"]["indexes"], serde_json::json!([]));
    let removed = value["data"]["removed"].as_array().expect("removed");
    assert_eq!(removed.len(), 1);
    assert!(Path::new(removed[0].as_str().expect("path")).ends_with("ace.db"));
    assert_eq!(scratch.cache_dirs().len(), 1);

    let again = scratch.run(&["cache", "clear"]);
    assert_eq!(again.code, Some(0));
    assert_eq!(again.stdout, "Removed 0 cached index(es).\n");

    let by_root = scratch.run(&["cache", "clear", "--root", other_text.as_str()]);
    assert_eq!(by_root.stdout, "Removed 1 cached index(es).\n");
    assert!(scratch.cache_dirs().is_empty());
}

#[test]
fn cache_clear_leaves_repo_local_indexes_alone() {
    let scratch = Scratch::new(&[
        ("a.ts", "export const a = 1;\n"),
        (".ace.json", "{\"indexDir\": \".\"}\n"),
    ]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
    let status = support::parity::run(
        command
            .args(["stats", "--quiet"])
            .current_dir(&scratch.root)
            .env_remove("ACE_INDEX_DIR")
            .env("HOME", &scratch.base)
            .env("XDG_CACHE_HOME", scratch.base.join("xdg"))
            .env_remove("ACE_ROOT"),
    )
    .status;
    assert!(status.success());
    let local = scratch.root.join(".ace").join("ace.db");
    assert!(local.exists());
    let output = support::parity::run(
        Command::new(env!("CARGO_BIN_EXE_ace"))
            .args(["cache", "clear", "--json"])
            .current_dir(&scratch.root)
            .env_remove("ACE_INDEX_DIR")
            .env("HOME", &scratch.base)
            .env("XDG_CACHE_HOME", scratch.base.join("xdg"))
            .env_remove("ACE_ROOT"),
    );
    assert_eq!(output.status.code(), Some(0));
    let value: Value = serde_json::from_slice(&output.stdout).expect("json");
    assert_eq!(value["data"]["removed"], serde_json::json!([]));
    assert!(local.exists());
}

#[test]
fn cache_prune_removes_missing_roots_and_old_entries() {
    let scratch = Scratch::two_files();
    assert_eq!(scratch.run(&["stats", "--quiet"]).code, Some(0));
    let gone = scratch.index.join("00000000000000bb");
    std::fs::create_dir_all(&gone).expect("mkdir");
    std::fs::write(gone.join("ace.db"), b"x").expect("db");
    let now = "2026-01-01T00:00:00.000Z";
    std::fs::write(
        gone.join("root.json"),
        format!("{{\"root\":\"/gone/root\",\"createdAt\":\"{now}\",\"lastUsedAt\":\"{now}\"}}"),
    )
    .expect("root.json");

    // Default 30 days: only the missing root goes.
    let json = scratch.run(&["cache", "prune", "--json"]);
    assert_eq!(json.code, Some(0), "{json:?}");
    let value = json.json();
    assert_eq!(value["data"]["action"], "prune");
    assert_eq!(
        value["data"]["removed"],
        serde_json::json!([gone.join("ace.db").to_string_lossy()])
    );
    assert!(!gone.exists());
    assert_eq!(scratch.cache_dirs().len(), 1);

    let kept = scratch.run(&["cache", "prune", "--older-than", "007d"]);
    assert_eq!(kept.stdout, "Removed 0 cached index(es).\n");
    // A cutoff of now removes an entry used before now. (Wait for the clock to move on.)
    std::thread::sleep(std::time::Duration::from_millis(5));
    let all = scratch.run(&["cache", "prune", "--older-than", "0d"]);
    assert_eq!(all.code, Some(0));
    assert_eq!(all.stdout, "Removed 1 cached index(es).\n");
    assert!(scratch.cache_dirs().is_empty());
}

#[test]
fn cache_clear_all_removes_every_cache_directory_it_recognises() {
    let scratch = Scratch::two_files();
    assert_eq!(scratch.run(&["stats", "--quiet"]).code, Some(0));
    std::fs::create_dir_all(scratch.index.join("notahash")).expect("mkdir");
    std::fs::write(scratch.index.join("README"), "keep").expect("write");
    let json = scratch.run(&["cache", "clear", "--all", "--json"]);
    assert_eq!(json.code, Some(0), "{json:?}");
    let value = json.json();
    assert_eq!(value["root"], scratch.root_text());
    assert_eq!(value["data"]["removed"].as_array().map(Vec::len), Some(1));
    assert_eq!(scratch.cache_dirs(), ["README", "notahash"]);
    let again = scratch.run(&["cache", "clear", "--all"]);
    assert_eq!(again.stdout, "Removed 0 cached index(es).\n");
}

#[test]
fn cache_on_an_unreadable_base_is_an_internal_error() {
    let scratch = Scratch::two_files();
    std::fs::write(&scratch.index, "not a directory").expect("write");
    let text = scratch.run(&["cache", "list"]);
    assert_eq!(text.code, Some(1), "{text:?}");
    assert_eq!(text.stdout, "");
    assert!(text.stderr.starts_with("[ace] error: "), "{text:?}");
    let json = scratch.run(&["cache", "list", "--json"]);
    assert_eq!(json.code, Some(1));
    let value = json.json();
    assert_eq!(value["command"], "cache");
    assert_eq!(value["error"]["code"], "internal");
    assert_eq!(json.stderr, "");
}

// ── environment and query notice ─────────────────────────────────

#[test]
fn daemon_and_debug_variables_are_accepted_and_ignored() {
    let scratch = Scratch::two_files();
    let plain = scratch.run(&["locate", "a.ts", "--quiet"]);
    for (key, value) in [
        ("ACE_NO_DAEMON", "0"),
        ("ACE_DEBUG", "1"),
        ("ACE_FRESHNESS", "strict"),
    ] {
        let output = scratch.run_with(&scratch.root, &["locate", "a.ts"], &[(key, value)]);
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, plain.stdout, "{key}");
        assert_eq!(output.stderr, "", "{key}");
    }
}

#[test]
fn ace_root_selects_the_root_for_reindex() {
    let scratch = Scratch::two_files();
    let root = scratch.root_text();
    let output = scratch.run_with(
        &scratch.base,
        &["reindex", "--json", "--quiet"],
        &[("ACE_ROOT", root.as_str())],
    );
    assert_eq!(output.code, Some(0), "{output:?}");
    assert_eq!(output.json()["root"], root);
    assert_eq!(output.json()["data"]["indexed"], 2);
}

#[test]
fn query_embed_notice_goes_to_stderr_unless_quiet() {
    let scratch = Scratch::two_files();
    let loud = scratch.run(&["query", "alpha"]);
    assert_eq!(loud.code, Some(0), "{loud:?}");
    assert!(
        loud.stderr
            .ends_with("ace: run \"ace embed\" to enable semantic results\n"),
        "{loud:?}"
    );
    let quiet = scratch.run(&["query", "alpha", "--quiet"]);
    assert_eq!(quiet.stdout, loud.stdout);
    assert_eq!(quiet.stderr, "");
    // The notice shows once per index, so the JSON run gets an index of its own.
    let fresh = Scratch::two_files();
    let json = fresh.run(&["query", "alpha", "--json"]);
    assert!(
        json.stderr
            .ends_with("ace: run \"ace embed\" to enable semantic results\n"),
        "{json:?}"
    );
}

/// The first query whose notice reaches the user records it; later queries skip it, and a
/// `--quiet` run neither shows nor records it.
#[test]
fn query_embed_notice_shows_once_per_index_q10() {
    let scratch = Scratch::two_files();
    let notice = "ace: run \"ace embed\" to enable semantic results
";
    let quiet = scratch.run(&["query", "alpha", "--quiet"]);
    assert_eq!(quiet.stderr, "");
    let first = scratch.run(&["query", "alpha"]);
    assert!(first.stderr.ends_with(notice), "{first:?}");
    let second = scratch.run(&["query", "beta"]);
    assert!(!second.stderr.contains("ace embed"), "{second:?}");
}

/// `refs` shows each call's source line grouped by file, hides partial-name matches once the exact
/// name matched (`--all` keeps them), and collapses a long run of calls in one function.
#[test]
fn refs_shows_call_text_grouped_by_file_r1_r2() {
    let scratch = Scratch::new(&[
        (
            "a.ts",
            "export function render() {}
export function prerender() {}
",
        ),
        (
            "b.ts",
            "import { render, prerender } from './a';
export function main() {
  render();
  render();
  render();
  render();
  prerender();
}
",
        ),
    ]);
    let out = scratch.run(&["refs", "render"]);
    assert_eq!(out.code, Some(0), "{out:?}");
    assert!(
        out.stdout.contains(
            "Usages (4 in 1 file):
  b.ts
"
        ),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains(
            "    3: render();  [in main]
    4: render();  [in main]
    … 2 more in main: lines 5, 6
"
        ),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("prerender();"), "{}", out.stdout);
    assert!(
        out.stdout.contains(
            "partial-name matches hidden because the name matched exactly; --all shows them)"
        ),
        "{}",
        out.stdout
    );
    let all = scratch.run(&["refs", "render", "--all"]);
    assert!(
        all.stdout.contains("… 3 more in main: lines 5, 6, 7"),
        "{}",
        all.stdout
    );
    let json = scratch.run(&["refs", "render", "--json"]);
    assert_eq!(json.json()["data"]["usages"][0]["text"], "render();");
}

/// A query result found through its body shows the body line with the most matched words.
#[test]
fn query_shows_the_matched_body_line_q11() {
    let scratch = Scratch::new(&[(
        "a.ts",
        "export function load() {
  const x = 1;
  if (!x) log('widget');
  throw new Error('cannot open widget cache');
}
",
    )]);
    let out = scratch.run(&["query", "widget cache", "--quiet"]);
    assert!(
        out.stdout.contains(
            "
    4: throw new Error('cannot open widget cache');"
        ),
        "{}",
        out.stdout
    );
    let json = scratch.run(&["query", "widget cache", "--json", "--quiet"]);
    assert_eq!(json.json()["data"]["results"][0]["matchLine"], 4);
}

/// `grep` lists the lines holding a text under their enclosing symbol, `--regex` and
/// `--ignore-case` widen it, and `--max` cuts with a closing line.
#[test]
fn grep_lists_lines_with_their_enclosing_symbol_t1() {
    let scratch = Scratch::new(&[
        (
            "a.ts",
            "export function load() {\n  const x = 1;\n  throw new Error('Cannot open cache');\n}\n",
        ),
        (
            "b.ts",
            "// cannot open cache here either\nexport const y = 2;\n",
        ),
    ]);
    let out = scratch.run(&["grep", "Cannot open cache", "--quiet"]);
    assert_eq!(out.code, Some(0), "{out:?}");
    assert_eq!(
        out.stdout,
        "a.ts\n  1-4  function load()\n    3: throw new Error('Cannot open cache');\n"
    );
    let wide = scratch.run(&["grep", "cannot open cache", "--ignore-case", "--quiet"]);
    assert!(
        wide.stdout
            .contains("b.ts\n  1: // cannot open cache here either\n"),
        "{}",
        wide.stdout
    );
    let regex = scratch.run(&[
        "grep",
        "open (cache|file)",
        "--regex",
        "--max",
        "1",
        "--quiet",
    ]);
    assert!(
        regex
            .stdout
            .ends_with("(1 more matches; 2 in 2 files in all; --max N shows more)\n"),
        "{}",
        regex.stdout
    );
    let json = scratch.run(&["grep", "Cannot open cache", "--json", "--quiet"]);
    assert_eq!(json.json()["data"]["results"][0]["symbolLine"], 1);
    let none = scratch.run(&["grep", "absent text", "--quiet"]);
    assert_ne!(none.code, Some(0), "{none:?}");
}

/// `search` and `locate` end with the count `--max` left out.
#[test]
fn search_and_locate_say_how_many_more_c2() {
    let scratch = Scratch::new(&[
        (
            "widget_a.ts",
            "export function widgetOne() {}\nexport function widgetTwo() {}\n",
        ),
        ("widget_b.ts", "export function widgetThree() {}\n"),
    ]);
    let search = scratch.run(&["search", "widget", "--max", "1", "--quiet"]);
    assert!(
        search.stdout.contains("(2 more; --max N shows more)"),
        "{}",
        search.stdout
    );
    let locate = scratch.run(&["locate", "widget", "--max", "1", "--quiet"]);
    assert!(
        locate.stdout.ends_with("(1 more; --max N shows more)\n"),
        "{}",
        locate.stdout
    );
    let all = scratch.run(&["locate", "widget", "--quiet"]);
    assert!(!all.stdout.contains("more;"), "{}", all.stdout);
}

/// `ace grep` prints each enclosing definition once, with its hits under it.
#[test]
fn grep_groups_hits_under_their_definition_t3() {
    let scratch = Scratch::new(&[(
        "a.rs",
        "pub fn load(path: &str) -> u8 {\n    log(\"cache miss\");\n    log(\"cache miss again\");\n    0\n}\n// cache miss at top level\n",
    )]);
    let out = scratch.run(&["grep", "cache miss", "--quiet"]);
    assert_eq!(
        out.stdout,
        "a.rs\n  1-5  pub fn load(path: &str) -> u8\n    2: log(\"cache miss\");\n    3: log(\"cache miss again\");\n  6: // cache miss at top level\n",
        "{}",
        out.stdout
    );
    let json = scratch.run(&["grep", "cache miss", "--quiet", "--json"]);
    assert_eq!(
        json.json()["data"]["results"][0]["symbolSignature"],
        "pub fn load(path: &str) -> u8"
    );
}

/// `grep -C N` prints context lines as `N- text` around each `N: text` match, merges windows that
/// touch, marks a gap with `--`, and never shows a later match as context (even one `--max` cut).
#[test]
fn grep_context_lines_merge_and_mark_gaps() {
    let scratch = Scratch::new(&[(
        "a.rs",
        "pub fn load(path: &str) -> u8 {\n    let a = 1;\n    log(\"cache miss\");\n    let b = 2;\n    log(\"cache miss again\");\n    let c = 3;\n    let d = 4;\n    let e = 5;\n    log(\"cache miss late\");\n    0\n}\n",
    )]);
    let out = scratch.run(&["grep", "cache miss", "-C", "1", "--quiet"]);
    assert_eq!(out.code, Some(0), "{out:?}");
    assert_eq!(
        out.stdout,
        "a.rs\n  1-11  pub fn load(path: &str) -> u8\n    2- let a = 1;\n    3: log(\"cache miss\");\n    4- let b = 2;\n    5: log(\"cache miss again\");\n    6- let c = 3;\n    --\n    8- let e = 5;\n    9: log(\"cache miss late\");\n    10- 0\n",
        "{}",
        out.stdout
    );
    // `-A` alone, attached count, and `--max` still counting matches, not printed lines.
    let cut = scratch.run(&["grep", "cache miss", "-A3", "--max", "1", "--quiet"]);
    assert!(
        cut.stdout.starts_with(
            "a.rs\n  1-11  pub fn load(path: &str) -> u8\n    3: log(\"cache miss\");\n    4- let b = 2;\n(2 more matches;"
        ),
        "{}",
        cut.stdout
    );
    // Counts above 10 are capped.
    let json = scratch.run(&["grep", "late", "--context=50", "--json", "--quiet"]);
    let data = &json.json()["data"];
    assert_eq!(data["context"]["before"], 10);
    assert_eq!(
        data["results"][0]["before"].as_array().map(Vec::len),
        Some(8)
    );
    assert_eq!(data["results"][0]["after"][1]["line"], 11);
    let bad = scratch.run(&["grep", "late", "-C", "x", "--quiet"]);
    assert_eq!(bad.code, Some(2), "{bad:?}");
}

/// `refs Owner::name` keeps what belongs to `Owner`.
#[test]
fn refs_owner_member_r4() {
    let scratch = Scratch::new(&[(
        "a.rs",
        "pub struct A;\nimpl A {\n    pub fn new() -> A { A }\n    pub fn again() -> A { Self::new() }\n}\n\
         pub struct B;\nimpl B {\n    pub fn new() -> B { B }\n}\n\
         fn make() { let _a = A::new(); let _b = B::new(); }\n",
    )]);
    let out = scratch.run(&["refs", "A::new", "--quiet"]);
    assert_eq!(out.code, Some(0), "{out:?}");
    let text = &out.stdout;
    assert!(text.contains("a.rs:3"), "{text}");
    assert!(!text.contains("a.rs:8"), "{text}");
    assert!(text.contains("4:") && text.contains("10:"), "{text}");
    assert!(text.contains("not tied to A"), "{text}");
    assert!(!text.contains("No references"), "{text}");
    let recv = Scratch::new(&[
        (
            "b.rs",
            "pub struct Rt;\nimpl Rt {\n    pub fn close(&self) {}\n}\nfn f() { let rt = make(); rt.close(); }\nfn g(x: X) { x.close(); let _ = x.close; }\n\
             fn k(q: Other) { q.close(); }\nfn m(w: &Arc<Rt>) { w.close(); }\nfn n() { let v =\n    Arc::new(Rt::new());\n    v.close(); }\n",
        ),
        ("c.rs", "fn h(pool: P) { pool.close(); pool.close(); }\n"),
    ]);
    let out = recv.run(&["refs", "Rt::close", "--quiet"]);
    assert!(out.stdout.contains("by receiver: pool 2"), "{}", out.stdout);
    assert!(out.stdout.contains("receiver named rt"), "{}", out.stdout);
    // Receivers declared as `&Arc<Rt>` (parameter) or built from `Arc::new(Rt::new())` (a `let`
    // whose value is on the next line) are kept; one declared as `Other` is dropped.
    assert!(
        out.stdout.contains("8: fn m(w: &Arc<Rt>)"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("11: v.close();"), "{}", out.stdout);
    assert!(
        out.stdout
            .contains("2 of these are calls on a receiver declared"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("7: fn k"), "{}", out.stdout);
    assert!(
        out.stdout
            .contains("1 of them are on receivers declared as another type"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains("No references"), "{}", out.stdout);
    // A call with an unknown receiver in a file that names `Rt` is listed as possible; a field is not.
    let possible = out.stdout.split("Possible calls").nth(1).unwrap_or("");
    assert!(possible.contains("6: fn g(x: X)"), "{}", out.stdout);
    assert!(possible.contains("(1 in 1 file)"), "{}", out.stdout);
}

/// `refs` takes several names and says when one has no references.
#[test]
fn refs_takes_several_names_r3() {
    let scratch = Scratch::new(&[(
        "a.rs",
        "pub fn used() {}\npub fn unused() {}\nfn caller() { used(); }\n",
    )]);
    let out = scratch.run(&["refs", "used", "unused", "missing_name", "--quiet"]);
    assert_eq!(out.code, Some(0), "{out:?}");
    let text = &out.stdout;
    let (used, rest) = text.split_once("== unused ==").expect("unused section");
    assert!(
        used.contains("== used ==") && used.contains("3:") && !used.contains("No references"),
        "{text}"
    );
    let (unused, missing) = rest
        .split_once("== missing_name ==")
        .expect("missing section");
    assert!(unused.contains("No references"), "{text}");
    assert!(
        missing.contains("No definitions or references found"),
        "{text}"
    );
    let many: String = (0..12)
        .map(|n| format!("fn c{n}() {{ used(); }}\n"))
        .collect();
    let busy = Scratch::new(&[(
        "a.rs",
        &format!("pub fn used() {{}}\npub fn other() {{}}\n{many}"),
    )]);
    let capped = busy.run(&["refs", "used", "other", "--quiet"]);
    assert!(
        capped.stdout.contains("4 more references in 1 file;"),
        "{}",
        capped.stdout
    );
    assert!(unused.contains("text checked"), "{text}");
    let texty = Scratch::new(&[(
        "a.rs",
        "pub fn lonely() {}\nfn other() { let s = \"lonely\"; }\n",
    )]);
    let out = texty.run(&["refs", "lonely", "--quiet"]);
    assert!(
        out.stdout.contains("appears 1 more times as text"),
        "{}",
        out.stdout
    );
}

/// `--in` keeps only results under a path or matching a glob.
#[test]
fn in_keeps_results_under_a_path_w1() {
    let scratch = Scratch::new(&[
        (
            "core/a.rs",
            "pub fn shared() {}\nfn use_a() { shared(); }\n",
        ),
        ("app/b.rs", "pub fn shared() {}\nfn use_b() { shared(); }\n"),
        ("app/c.ts", "export function shared() {}\n"),
    ]);
    let search = scratch.run(&["search", "shared", "--in", "core", "--quiet"]);
    assert!(
        search.stdout.contains("core/a.rs") && !search.stdout.contains("app/"),
        "{}",
        search.stdout
    );
    let glob = scratch.run(&["search", "shared", "--in", "*.ts", "--quiet"]);
    assert!(
        glob.stdout.contains("app/c.ts") && !glob.stdout.contains(".rs"),
        "{}",
        glob.stdout
    );
    let refs = scratch.run(&["refs", "shared", "--in", "app/**", "--quiet"]);
    assert!(
        refs.stdout.contains("app/b.rs") && !refs.stdout.contains("core/"),
        "{}",
        refs.stdout
    );
    let grep = scratch.run(&[
        "grep", "shared()", "--in", "core", "--in", "app/c.ts", "--quiet",
    ]);
    assert!(
        grep.stdout.contains("core/a.rs")
            && grep.stdout.contains("app/c.ts")
            && !grep.stdout.contains("app/b.rs"),
        "{}",
        grep.stdout
    );
    let narrow = scratch.run(&["refs", "shared", "--in", "core", "--quiet"]);
    assert!(
        narrow.stdout.contains("more matches outside --in"),
        "{}",
        narrow.stdout
    );
}

/// `ace mcp` answers initialize, tools/list and tools/call over stdio.
#[test]
fn mcp_serves_tools_over_stdio_t2() {
    use std::io::Write as _;
    let scratch = Scratch::two_files();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ace"))
        .args(["mcp", "--root", &scratch.root_text()])
        .env("ACE_INDEX_DIR", &scratch.index)
        .env("ACE_NO_DAEMON", "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("runs ace mcp");
    let input = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ace_search","arguments":{"name":"alpha"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"ace_refs","arguments":{"name":"nothing_here"}}}"#,
        "\n",
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let replies: Vec<Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 4, "{replies:?}");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "ace");
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 8);
    let text = replies[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("a.ts:1"), "{text}");
    assert_eq!(replies[2]["result"]["isError"], false);
    assert_eq!(replies[3]["result"]["isError"], true);
}

/// Repo-local `cache clear` warns and deletes nothing.
#[test]
fn repo_local_cache_clear_warns() {
    let scratch = Scratch::new(&[
        ("a.ts", "export const a = 1;\n"),
        (".ace.json", "{\"indexDir\": \".\"}\n"),
    ]);
    let xdg = scratch.base.join("xdg").to_string_lossy().into_owned();
    let home = scratch.base.to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let output = support::parity::run(
            Command::new(env!("CARGO_BIN_EXE_ace"))
                .args(args)
                .current_dir(&scratch.root)
                .env_remove("ACE_INDEX_DIR")
                .env("HOME", &home)
                .env("XDG_CACHE_HOME", &xdg)
                .env_remove("ACE_ROOT"),
        );
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    run(&["stats", "--quiet"]);
    let local = scratch.root.join(".ace").join("ace.db");
    assert!(local.exists());
    let value: Value = serde_json::from_str(&run(&["cache", "clear", "--json"])).expect("json");
    assert_eq!(value["data"]["removed"], serde_json::json!([]));
    assert_eq!(
        value["warnings"],
        serde_json::json!([format!(
            "Repo-local index {} is not managed by ace cache; delete it to rebuild.",
            local.display()
        )])
    );
    assert!(local.exists());
}

/// Runs `ace` in `cwd` in repo-local mode (no `ACE_INDEX_DIR`, caches under `scratch.base`).
fn run_repo_local(scratch: &Scratch, cwd: &Path, args: &[&str]) -> Output {
    let vars_removed = support::parity::run(
        Command::new(env!("CARGO_BIN_EXE_ace"))
            .args(args)
            .current_dir(cwd)
            .env_remove("ACE_INDEX_DIR")
            .env("ACE_NO_DAEMON", "1")
            .env("HOME", &scratch.base)
            .env("XDG_CACHE_HOME", scratch.base.join("xdg"))
            .env_remove("ACE_ROOT"),
    );
    Output {
        code: vars_removed.status.code(),
        stdout: String::from_utf8_lossy(&vars_removed.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&vars_removed.stderr).into_owned(),
    }
}

fn symbol_count(output: &Output) -> u64 {
    let value: Value = serde_json::from_str(&output.stdout).expect("json");
    value["data"]["totalSymbols"].as_u64().expect("symbols")
}

/// An earlier build's `<root>/.ace.db` moves into `.ace/` on first use, rows kept (no re-index).
#[test]
fn repo_local_index_moves_into_the_ace_directory() {
    let scratch = Scratch::new(&[
        (
            "a.ts",
            "export const a = 1;
export function f() {}
",
        ),
        (
            ".ace.json",
            "{\"indexDir\": \".\"}
",
        ),
    ]);
    let first = run_repo_local(&scratch, &scratch.root, &["stats", "--json"]);
    assert_eq!(first.code, Some(0), "{}", first.stderr);
    let symbols = symbol_count(&first);
    // Make it look like an earlier build's layout.
    let current = scratch.root.join(".ace").join("ace.db");
    let legacy = scratch.root.join(".ace.db");
    std::fs::rename(&current, &legacy).expect("move back");
    std::fs::remove_dir_all(scratch.root.join(".ace")).expect("rm .ace");

    let second = run_repo_local(&scratch, &scratch.root, &["stats", "--json"]);
    assert_eq!(second.code, Some(0), "{}", second.stderr);
    assert!(current.exists(), "moved");
    for suffix in ["", "-wal", "-shm", "-lock"] {
        let mut name = legacy.as_os_str().to_owned();
        name.push(suffix);
        assert!(!PathBuf::from(name).exists(), "old {suffix} removed");
    }
    assert!(!second.stderr.contains("indexed"), "{}", second.stderr);
    assert_eq!(symbol_count(&second), symbols);
    assert_eq!(
        std::fs::read_to_string(scratch.root.join(".ace").join(".gitignore")).expect("ignore"),
        "*
"
    );
}

/// With both layouts present the new one wins, one line names the leftover, and `cache clear`
/// removes it.
#[test]
fn repo_local_leftover_is_named_and_cleared() {
    let scratch = Scratch::new(&[
        (
            "a.ts",
            "export const a = 1;
",
        ),
        (
            ".ace.json",
            "{\"indexDir\": \".\"}
",
        ),
    ]);
    assert_eq!(
        run_repo_local(&scratch, &scratch.root, &["stats", "--quiet"]).code,
        Some(0)
    );
    let current = scratch.root.join(".ace").join("ace.db");
    let legacy = scratch.root.join(".ace.db");
    std::fs::copy(&current, &legacy).expect("copy");

    let stats = run_repo_local(&scratch, &scratch.root, &["stats"]);
    assert_eq!(stats.code, Some(0), "{}", stats.stderr);
    assert!(
        stats.stderr.contains("leftover index") && stats.stderr.contains(".ace.db"),
        "{}",
        stats.stderr
    );
    let clear = run_repo_local(&scratch, &scratch.root, &["cache", "clear", "--json"]);
    assert_eq!(clear.code, Some(0), "{}", clear.stderr);
    let value: Value = serde_json::from_str(&clear.stdout).expect("json");
    assert_eq!(
        value["data"]["removed"],
        serde_json::json!([legacy.to_string_lossy()])
    );
    assert!(!legacy.exists());
    assert!(current.exists());
    let again = run_repo_local(&scratch, &scratch.root, &["stats"]);
    assert!(!again.stderr.contains("leftover"), "{}", again.stderr);
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The repo-local directory ignores itself: `git status` stays clean in the main checkout and
/// in a linked worktree, with no edit to `.gitignore` or `info/exclude`.
#[test]
fn repo_local_directory_keeps_git_status_clean() {
    let scratch = Scratch::new(&[
        (
            "a.ts",
            "export const a = 1;
",
        ),
        (
            ".ace.json",
            "{\"indexDir\": \".\"}
",
        ),
    ]);
    if git(&scratch.root, &["init", "-q"]).is_none() {
        return; // git is not installed
    }
    git(&scratch.root, &["add", "-A"]).expect("add");
    git(&scratch.root, &["commit", "-q", "-m", "init"]).expect("commit");
    assert_eq!(
        run_repo_local(&scratch, &scratch.root, &["stats", "--quiet"]).code,
        Some(0)
    );
    assert!(scratch.root.join(".ace").join("ace.db").exists());
    assert_eq!(
        git(&scratch.root, &["status", "--porcelain"]).as_deref(),
        Some("")
    );

    let worktree = scratch.base.join("wt");
    let worktree_text = worktree.to_string_lossy().into_owned();
    git(&scratch.root, &["worktree", "add", "-q", &worktree_text]).expect("worktree");
    assert_eq!(
        run_repo_local(&scratch, &worktree, &["stats", "--quiet"]).code,
        Some(0)
    );
    assert!(worktree.join(".ace").join("ace.db").exists());
    assert_eq!(
        git(&worktree, &["status", "--porcelain"]).as_deref(),
        Some("")
    );
    assert_eq!(
        git(&scratch.root, &["status", "--porcelain"]).as_deref(),
        Some("")
    );
}

/// A relative `XDG_CACHE_HOME` is ignored, so the index goes under `$HOME/.cache`, not into the
/// project, and `locate g` finds only `g.ts`.
#[test]
fn relative_xdg_cache_home_is_ignored() {
    let scratch = Scratch::new(&[("g.ts", "export const g = 1;\n")]);
    let home = scratch.base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let home_text = home.to_string_lossy().into_owned();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ace"));
    let output = support::parity::run(
        command
            .args(["locate", "g", "--quiet"])
            .current_dir(&scratch.root)
            .env_remove("ACE_INDEX_DIR")
            .env("HOME", &home_text)
            .env("XDG_CACHE_HOME", "xdg")
            .env_remove("ACE_ROOT"),
    );
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("g.ts"), "{stdout}");
    assert!(!stdout.contains("root.json"), "{stdout}");
    assert!(!scratch.root.join("xdg").exists());
    assert!(home.join(".cache/ace/indexes").is_dir());
}

/// This binary's tests once more, through a daemon, compared with their one-shot run.
#[test]
fn parity_through_the_daemon() {
    support::parity::drive(env!("CARGO_CRATE_NAME"));
}
