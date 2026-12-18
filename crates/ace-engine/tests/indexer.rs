//! Tests for the indexer and the command functions on temporary trees.
//! Each test uses its own root and index directory; nothing reads the process environment.
#![expect(
    clippy::disallowed_methods,
    reason = "tests take their switches from the environment"
)]

use ace_core::request::{
    Command, GlobalOptions, InspectRequest, LsRequest, QueryRequest, RefsRequest, Request,
};
use ace_engine::commands::{self, RunEnv};
use ace_engine::indexer::{self, IndexHooks, IndexOptions, IndexSummary, NoHooks};
use ace_engine::location::{self, Env};
use ace_store::Store;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant, SystemTime};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fresh directory under the cargo test scratch area, removed on drop (canonical path).
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Temp {
        let path = ace_engine::platform::canonicalize(&std::env::temp_dir())
            .expect("canonical temp dir")
            .join(format!(
                "p9-{label}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Temp(ace_engine::platform::canonicalize(&path).expect("canonicalize"))
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn join(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }
    fn write(&self, relative: &str, content: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_env(index_dir: &Path, threads: usize) -> RunEnv {
    RunEnv {
        env: Env {
            ace_index_dir: Some(index_dir.to_string_lossy().into_owned()),
            ..Env::default()
        },
        index: IndexOptions {
            threads,
            trace: false,
            no_gitignore: false,
            global_ignore: None,
        },
        embed: Default::default(),
    }
}

fn request(root: &Path, command: Command) -> Request {
    Request {
        global: GlobalOptions {
            json: true,
            quiet: true,
            root: Some(root.to_string_lossy().into_owned()),
        },
        command,
    }
}

fn dump(root: &Path, env: &RunEnv) -> String {
    commands::dump_index(&request(root, Command::DumpIndex), root, env, &mut NoHooks)
        .expect("dump-index")
}

/// Dump lines keyed by path (the header line dropped).
fn dump_files(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .skip(1)
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).expect("json line");
            (
                value["path"].as_str().expect("path").to_string(),
                line.to_string(),
            )
        })
        .collect()
}

fn open_store(root: &Path, env: &RunEnv) -> Store {
    let location = location::locate_index(root, root, &env.env).expect("location");
    Store::open(&location.db_path).expect("open store")
}

fn index(root: &Path, env: &RunEnv) -> IndexSummary {
    let mut store = open_store(root, env);
    indexer::index_project_with(root, &mut store, &mut NoHooks, &env.index).expect("index")
}

/// Sets a file's mtime forward so change detection sees an edit even within one clock tick.
fn bump_mtime(path: &Path, seconds: u64) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open for mtime");
    file.set_modified(SystemTime::now() + Duration::from_secs(seconds))
        .expect("set mtime");
}

fn sample_tree(temp: &Temp) {
    temp.write(
        "src/widget.ts",
        "/** A widget. */\nexport class Widget {\n  draw(): void { render(this); }\n  size = 3;\n}\nexport function render(w: Widget) { return w.draw(); }\n",
    );
    temp.write(
        "src/util/math.ts",
        "import { Widget } from \"../widget\";\nexport const PI = 3.14;\nexport function area(r: number) { return PI * r * r; }\nnew Widget();\n",
    );
    temp.write(
        "lib/legacy.js",
        "function Legacy() {}\nLegacy.prototype.run = function () { return 1; };\nmodule.exports = Legacy;\n",
    );
    temp.write(
        "native/api.h",
        "#define ACE_API\nnamespace ui {\nclass Panel {\n public:\n  ACE_API void show();\n};\n}\n",
    );
    temp.write(
        "native/panel.cpp",
        "#include \"api.h\"\nnamespace ui {\nACE_API void Panel::show() { helper(); }\n}\n",
    );
    temp.write("data/schema.sql", "CREATE TABLE t (id INTEGER);\n");
    for i in 0..40 {
        temp.write(
            &format!("gen/file{i:02}.ts"),
            &format!("export function f{i}(x: number) {{ return x + {i}; }}\nf{i}(1);\n"),
        );
    }
}

#[test]
fn thread_count_one_equals_four() {
    let root = Temp::new("threads");
    sample_tree(&root);
    let one = Temp::new("threads-idx1");
    let four = Temp::new("threads-idx4");
    let a = dump(root.path(), &run_env(one.path(), 1));
    let b = dump(root.path(), &run_env(four.path(), 4));
    assert!(
        a.starts_with("{\"format\":\"ace-index-dump/1\",\"files\":46}\n"),
        "{a:.80}"
    );
    assert_eq!(a, b);
}

/// Records the `ACE_TRACE_STAGES` lines.
#[derive(Default)]
struct TraceHooks {
    lines: Vec<String>,
}

impl IndexHooks for TraceHooks {
    fn progress(&mut self, _done: usize, _total: usize) {}
    fn writer_wait(&mut self, _report: &indexer::LockWaitReport) {}
    fn trace(&mut self, line: &str) {
        self.lines.push(line.to_owned());
    }
}

/// An index run with stage tracing on: its summary and the trace line's `mode`.
fn index_traced(root: &Path, env: &RunEnv) -> (IndexSummary, String) {
    let mut store = open_store(root, env);
    let mut hooks = TraceHooks::default();
    let options = IndexOptions {
        trace: true,
        ..env.index.clone()
    };
    let summary =
        indexer::index_project_with(root, &mut store, &mut hooks, &options).expect("index");
    let line = hooks.lines.last().expect("a trace line");
    let value: serde_json::Value = serde_json::from_str(line).expect("trace json");
    let mode = value["mode"].as_str().expect("mode").to_owned();
    (summary, mode)
}

#[test]
fn header_edit_changes_the_rule_key_and_reextracts_the_c_family_files() {
    let root = Temp::new("macro");
    sample_tree(&root);
    let idx = Temp::new("macro-idx");
    let env = run_env(idx.path(), 4);
    let first = index(root.path(), &env);
    assert_eq!(first.indexed, 46);
    let key_before = open_store(root.path(), &env)
        .get_meta("macroRules")
        .expect("meta");
    assert_eq!(key_before.as_deref(), Some("ACE_API"));

    // Unchanged tree: nothing re-extracted.
    assert_eq!(index(root.path(), &env).indexed, 0);

    root.write(
        "native/api.h",
        "#define ACE_API\n#define ACE_EXPORT\nnamespace ui {\nclass Panel {\n public:\n  ACE_API void show();\n};\n}\n",
    );
    bump_mtime(&root.join("native/api.h"), 5);
    // The rules apply to C-family files only: the header and `panel.cpp` are re-extracted, the
    // 44 other files keep their rows.
    let (second, mode) = index_traced(root.path(), &env);
    assert_eq!(
        second.indexed, 2,
        "only the C-family files are re-extracted"
    );
    assert_eq!(second.cached, 44);
    assert_eq!(mode, "incremental");
    let key_after = open_store(root.path(), &env)
        .get_meta("macroRules")
        .expect("meta");
    assert_eq!(key_after.as_deref(), Some("ACE_API,ACE_EXPORT"));

    // A header edit that keeps the rules re-extracts only that header.
    root.write(
        "native/api.h",
        "#define ACE_API\n#define ACE_EXPORT\nnamespace ui {\nclass Panel {\n public:\n  ACE_API void show();\n  void hide();\n};\n}\n",
    );
    bump_mtime(&root.join("native/api.h"), 10);
    assert_eq!(index(root.path(), &env).indexed, 1);

    let fresh = Temp::new("macro-fresh");
    assert_eq!(
        dump(root.path(), &env),
        dump(root.path(), &run_env(fresh.path(), 2))
    );
}

/// When most files are C-family, a rule change re-extracts the tree as one bulk build, as a cold
/// build would: the forced files are most of it anyway.
#[test]
fn a_rule_change_in_a_mostly_c_family_tree_is_one_bulk_build() {
    let root = Temp::new("macro-bulk");
    root.write(
        "api.h",
        "#define API\nclass Panel { public: API void show(); };\n",
    );
    root.write(
        "panel.cpp",
        "#include \"api.h\"\nAPI void Panel::show() {}\n",
    );
    root.write("util.c", "int helper(int x) { return x; }\n");
    root.write("tool.ts", "export function tool() {}\n");
    let idx = Temp::new("macro-bulk-idx");
    let env = run_env(idx.path(), 2);
    assert_eq!(index(root.path(), &env).indexed, 4);

    root.write(
        "api.h",
        "#define API\n#define EXTRA\nclass Panel { public: API void show(); };\n",
    );
    bump_mtime(&root.join("api.h"), 5);
    let (summary, mode) = index_traced(root.path(), &env);
    assert_eq!(mode, "bulk");
    assert_eq!(summary.indexed, 4);

    let fresh = Temp::new("macro-bulk-fresh");
    assert_eq!(
        dump(root.path(), &env),
        dump(root.path(), &run_env(fresh.path(), 2))
    );
}

#[test]
fn edited_file_is_reinserted_with_order_preserved() {
    let root = Temp::new("edit");
    sample_tree(&root);
    let idx = Temp::new("edit-idx");
    let env = run_env(idx.path(), 3);
    index(root.path(), &env);
    root.write(
        "src/widget.ts",
        "/** A widget. */\nexport class Widget {\n  draw(): void { render(this); paint(this); }\n  size = 4;\n  resize(n: number) { this.size = n; }\n}\nexport function render(w: Widget) { return w.draw(); }\nfunction paint(w: Widget) {}\n",
    );
    bump_mtime(&root.join("src/widget.ts"), 5);
    // Touch without a content change: only mtime is stored, nothing re-extracted.
    bump_mtime(&root.join("lib/legacy.js"), 5);
    let summary = index(root.path(), &env);
    assert_eq!(summary.indexed, 1);
    let incremental = dump(root.path(), &env);
    let fresh = Temp::new("edit-fresh");
    let cold = dump(root.path(), &run_env(fresh.path(), 1));
    assert_eq!(dump_files(&incremental), dump_files(&cold));
    assert!(incremental.contains("\"resize\""));

    // Add and delete keep the index equal to a cold build too.
    root.write("src/added.ts", "export const ADDED = 1;\n");
    std::fs::remove_file(root.join("gen/file03.ts")).expect("delete");
    let summary = index(root.path(), &env);
    assert_eq!((summary.indexed, summary.removed), (1, 1));
    let fresh = Temp::new("edit-fresh2");
    assert_eq!(
        dump(root.path(), &env),
        dump(root.path(), &run_env(fresh.path(), 4))
    );
}

#[test]
fn minified_and_generated_files_are_not_indexed() {
    let root = Temp::new("minified");
    root.write("src/app.min.js", "function a(){return 1}\n");
    root.write("src/vendor.bundle.js", "function b(){return 2}\n");
    root.write("src/min.js", "export function keptMin() {}\n");
    let long_line = format!("var x = [{}];", "1,".repeat(2500));
    root.write("src/packed.js", &long_line);
    // One long line among many short ones keeps the average under 500: still indexed.
    let mut hand = String::from("export function handWritten() {}\n");
    hand.push_str(&format!("const table = \"{}\";\n", "a".repeat(2100)));
    for i in 0..40 {
        hand.push_str(&format!("const v{i} = {i};\n"));
    }
    root.write("src/hand.js", &hand);
    root.write("src/blob.ts", "export const a = 1;\u{0}\n");
    let idx = Temp::new("minified-idx");
    let env = run_env(idx.path(), 2);
    let files = dump_files(&dump(root.path(), &env));
    let paths: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(paths, ["src/hand.js", "src/min.js"]);

    // A file that becomes minified loses its row.
    root.write("src/min.js", &long_line);
    bump_mtime(&root.join("src/min.js"), 5);
    let files = dump_files(&dump(root.path(), &env));
    assert_eq!(files.keys().collect::<Vec<_>>(), ["src/hand.js"]);
}

#[test]
fn two_concurrent_cold_builds_both_succeed() {
    let root = Arc::new(Temp::new("concurrent"));
    sample_tree(&root);
    let idx = Arc::new(Temp::new("concurrent-idx"));
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let (root, idx, barrier) = (root.clone(), idx.clone(), barrier.clone());
            std::thread::spawn(move || {
                let env = run_env(idx.path(), 2);
                let mut store = open_store(root.path(), &env);
                barrier.wait();
                indexer::index_project_with(root.path(), &mut store, &mut NoHooks, &env.index)
            })
        })
        .collect();
    let results: Vec<IndexSummary> = handles
        .into_iter()
        .map(|handle| handle.join().expect("thread").expect("index"))
        .collect();
    // One build did the work; the other waited, then found the index up to date (or both
    // indexed if the second checked after the first committed nothing yet).
    assert!(
        results.iter().any(|summary| summary.indexed == 46),
        "{results:?}"
    );
    let env = run_env(idx.path(), 1);
    assert_eq!(index(root.path(), &env).indexed, 0);
    let fresh = Temp::new("concurrent-fresh");
    assert_eq!(
        dump(root.path(), &env),
        dump(root.path(), &run_env(fresh.path(), 4))
    );
}

/// Every path under `dir` with its size and mtime.
fn tree_state(dir: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in std::fs::read_dir(&current).expect("read_dir") {
            let entry = entry.expect("entry");
            let metadata = entry.metadata().expect("metadata");
            if metadata.is_dir() {
                stack.push(entry.path());
            }
            // A directory's own mtime is not stable on every filesystem (NTFS refreshes it lazily
            // as children change); entries appearing or vanishing are still caught as paths.
            let state = if metadata.is_dir() {
                (0, SystemTime::UNIX_EPOCH)
            } else {
                (metadata.len(), metadata.modified().expect("mtime"))
            };
            out.insert(entry.path(), state);
        }
    }
    out
}

#[test]
fn read_commands_write_nothing_under_the_root() {
    let root = Temp::new("readonly");
    sample_tree(&root);
    let idx = Temp::new("readonly-idx");
    let env = run_env(idx.path(), 2);
    let before = tree_state(root.path());
    let query = |text: &str| QueryRequest {
        query: Some(text.to_string()),
        ..QueryRequest::default()
    };
    let requests = [
        Command::Stats,
        Command::Search(query("Widget")),
        Command::Locate(query("math")),
        Command::Refs(RefsRequest {
            symbol: Some("render".into()),
            ..RefsRequest::default()
        }),
        Command::Ls(LsRequest {
            dir: Some("src".into()),
            tree: true,
        }),
        Command::Inspect(InspectRequest {
            file: Some("src/widget.ts".into()),
            ..InspectRequest::default()
        }),
        Command::Inspect(InspectRequest {
            file: Some("native/panel.cpp".into()),
            level: Some("l0".into()),
            ..InspectRequest::default()
        }),
    ];
    for command in requests {
        let envelope = commands::run_with(
            &request(root.path(), command),
            root.path(),
            &env,
            &ace_embed::DefaultLoader,
            &mut NoHooks,
        )
        .expect("command");
        assert!(envelope.ok);
    }
    assert_eq!(tree_state(root.path()), before);
    assert!(idx.path().read_dir().expect("index dir").next().is_some());
}

#[test]
fn commands_report_the_oracle_errors() {
    let root = Temp::new("errors");
    sample_tree(&root);
    let idx = Temp::new("errors-idx");
    let env = run_env(idx.path(), 2);
    let run = |command: Command| {
        commands::run_with(
            &request(root.path(), command),
            root.path(),
            &env,
            &ace_embed::DefaultLoader,
            &mut NoHooks,
        )
    };
    let error = run(Command::Search(QueryRequest {
        query: Some("zzzzqqq".into()),
        exact: true,
        ..QueryRequest::default()
    }))
    .expect_err("no match");
    assert_eq!(error.exit_code(), 4);
    assert_eq!(error.message, "No symbols matching \"zzzzqqq\" found.");
    let error = run(Command::Inspect(InspectRequest {
        file: Some("nope.ts".into()),
        ..InspectRequest::default()
    }))
    .expect_err("missing");
    assert_eq!(
        error.message,
        format!("File not found: {}", root.join("nope.ts").display())
    );
    let error = run(Command::Ls(LsRequest {
        dir: Some("empty".into()),
        tree: false,
    }))
    .expect_err("empty dir");
    assert_eq!(
        error.message,
        format!("No indexed files in \"{}\".", root.join("empty").display())
    );
    let envelope = run(Command::Stats).expect("stats");
    assert_eq!(envelope.data["indexedFiles"], 46);
    assert_eq!(envelope.data["languages"][0]["extension"], "ts");
}

// ── A killed build leaves the previous state ─────────────────────

const CHILD_ROOT: &str = "ACE_P9_CHILD_ROOT";
const CHILD_INDEX: &str = "ACE_P9_CHILD_INDEX";
const CHILD_MARKER: &str = "ACE_P9_CHILD_MARKER";

/// Writes the marker once the bulk transaction holds rows, then hangs until killed.
struct HangHooks {
    marker: PathBuf,
}

impl IndexHooks for HangHooks {
    fn progress(&mut self, done: usize, _total: usize) {
        if done == 2 {
            std::fs::write(&self.marker, "in bulk").expect("marker");
            std::thread::sleep(Duration::from_secs(120));
        }
    }
    fn writer_wait(&mut self, _report: &indexer::LockWaitReport) {}
}

/// Not a test of its own: the body of the child process `killed_build_leaves_the_previous_state`
/// starts. Does nothing unless the child variables are set.
#[test]
fn child_bulk_build() {
    let (Ok(root), Ok(index_dir), Ok(marker)) = (
        std::env::var(CHILD_ROOT),
        std::env::var(CHILD_INDEX),
        std::env::var(CHILD_MARKER),
    ) else {
        return;
    };
    let root = PathBuf::from(root);
    let env = run_env(Path::new(&index_dir), 1);
    let mut store = open_store(&root, &env);
    let mut hooks = HangHooks {
        marker: PathBuf::from(marker),
    };
    let _ = indexer::index_project_with(&root, &mut store, &mut hooks, &env.index);
}

#[test]
fn killed_build_leaves_the_previous_state() {
    let root = Temp::new("killed");
    sample_tree(&root);
    let idx = Temp::new("killed-idx");
    let env = run_env(idx.path(), 2);
    let previous = dump(root.path(), &env);

    // A stale extractor version invalidates every row, so the next build is one bulk
    // transaction; the new header also changes the macro rules.
    open_store(root.path(), &env)
        .set_meta("symbolExtractorVersion", "stale")
        .expect("set meta");
    root.write("native/extra.h", "#define ACE_EXTRA\n");
    let marker = root.path().parent().expect("parent").join(format!(
        "p9-marker-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_file(&marker);
    let mut child = std::process::Command::new(std::env::current_exe().expect("test exe"))
        .args([
            "child_bulk_build",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ROOT, root.path())
        .env(CHILD_INDEX, idx.path())
        .env(CHILD_MARKER, &marker)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn child");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "child never reached the bulk build"
        );
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!("child exited early: {status}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().expect("kill child");
    let _ = child.wait();
    let _ = std::fs::remove_file(&marker);

    // The committed state is the one before the killed build.
    let store = open_store(root.path(), &env);
    let mut paths = Vec::new();
    store
        .for_each_file(&mut |file| paths.push(file.relative_path))
        .expect("read");
    assert_eq!(paths.len(), 46);
    assert!(!paths.iter().any(|path| path == "native/extra.h"));
    assert_eq!(
        store.get_meta("macroRules").expect("meta").as_deref(),
        Some("ACE_API")
    );
    drop(store);

    // The next build completes and equals a cold build.
    let after = dump(root.path(), &env);
    assert_ne!(after, previous);
    let fresh = Temp::new("killed-fresh");
    assert_eq!(after, dump(root.path(), &run_env(fresh.path(), 4)));
}

/// `summary.cached` (printed as `(C cached)`) counts the files whose stored row was reused, not
/// the rows before the run.
#[test]
fn cached_counts_reused_files() {
    let run = |root: &Path, env: &RunEnv, mode: indexer::IndexMode| {
        let mut store = open_store(root, env);
        indexer::index_project_mode(root, &mut store, &mut NoHooks, &env.index, mode)
            .expect("index")
    };
    let normal = indexer::IndexMode::Normal;
    let root = Temp::new("cached");
    for name in ["a", "b", "c"] {
        root.write(
            &format!("{name}.ts"),
            &format!("export const {name} = 1;\n"),
        );
    }
    let idx = Temp::new("cached-idx");
    let env = run_env(idx.path(), 2);
    let cold = run(root.path(), &env, normal);
    assert_eq!((cold.indexed, cold.cached), (3, 0));

    // Edit 1 of 3.
    root.write("b.ts", "export const b = 22;\n");
    bump_mtime(&root.join("b.ts"), 5);
    let summary = run(root.path(), &env, normal);
    assert_eq!((summary.indexed, summary.cached), (1, 2), "edit");

    // Add 1 to 3.
    root.write("d.ts", "export const d = 1;\n");
    let summary = run(root.path(), &env, normal);
    assert_eq!((summary.indexed, summary.cached), (1, 3), "add");

    // Rebuild after editing 1 of 4.
    root.write("a.ts", "export const a = 11;\n");
    bump_mtime(&root.join("a.ts"), 10);
    let summary = run(root.path(), &env, indexer::IndexMode::Rebuild);
    assert_eq!(
        (summary.indexed, summary.changed, summary.cached),
        (4, 1, 3),
        "rebuild"
    );
}
