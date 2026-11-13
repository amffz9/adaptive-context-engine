//! Packet M2a tests: `reindex`, `cache list|prune|clear`, the index location additions and the
//! stderr lines. Contract `plans/rust-port/contracts/maintenance.md`; translated from
//! `tests/index-location.test.mjs` and `tests/engine.test.mjs` (section 13) plus the recorded
//! examples (section 14) that do not depend on timing. Temporary directories only; nothing reads
//! the process environment.

#[path = "support/os.rs"]
mod os;
use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{Envelope, ErrorCode};
use ace_engine::commands::{self, RunEnv};
use ace_engine::indexer::{
    self, IndexHooks, IndexMode, IndexOptions, IndexSummary, NoHooks, StderrHooks,
    progress_interval,
};
use ace_engine::location::{
    self, Env, cache_directory, clear_all_cached_indexes, index_directory, index_location,
    list_cached_indexes, locate_index, prepare_index_location, root_key, touch_root_metadata,
};
use ace_engine::maintenance::{
    CACHE_USAGE, CWD_BASE_REFUSAL, CacheRequest, ReindexRequest, cmd_reindex, render_cache_text,
    render_reindex_text, run_cache,
};
use ace_store::Store;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fresh directory under the cargo test scratch area, removed on drop (canonical path).
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Temp {
        let path = ace_engine::platform::canonicalize(&std::env::temp_dir())
            .expect("canonical temp dir")
            .join(format!(
                "m2a-{label}-{}-{}",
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
    fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write");
        path
    }
    fn mkdir(&self, relative: &str) -> PathBuf {
        let path = self.0.join(relative);
        std::fs::create_dir_all(&path).expect("mkdir");
        path
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn env_with_dir(index_dir: &Path) -> Env {
    Env {
        ace_index_dir: Some(text(index_dir)),
        home: Some("/nonexistent-home".into()),
        ..Env::default()
    }
}

fn run_env(env: Env) -> RunEnv {
    RunEnv {
        env,
        index: IndexOptions {
            threads: 2,
            trace: false,
        },
        embed: Default::default(),
    }
}

type Hooks = StderrHooks<Vec<u8>>;

fn hooks(quiet: bool, interval_ms: u64) -> Hooks {
    StderrHooks::new(quiet, Duration::from_millis(interval_ms), Vec::new())
}

fn lines(hooks: Hooks) -> Vec<String> {
    String::from_utf8(hooks.into_inner())
        .expect("utf8")
        .lines()
        .map(str::to_string)
        .collect()
}

/// The `indexed` line with its milliseconds masked.
fn mask_ms(line: &str) -> String {
    match line.rfind(" in ") {
        Some(at) if line.ends_with("ms") => format!("{} in Tms", &line[..at]),
        _ => line.to_string(),
    }
}

/// Indexes `root` as any command does (location prepared, normal run).
fn build(root: &Path, env: &Env) -> IndexSummary {
    let location = locate_index(root, root, env).expect("location");
    let mut store = Store::open(&location.db_path).expect("open");
    indexer::index_project_with(root, &mut store, &mut NoHooks, &run_env(env.clone()).index)
        .expect("index")
}

fn reindex(root: &Path, env: &Env, hooks: &mut dyn IndexHooks) -> Envelope {
    cmd_reindex(
        &ReindexRequest {
            root: Some(text(root)),
        },
        root,
        &run_env(env.clone()),
        hooks,
    )
    .expect("reindex")
}

fn cache(positionals: &[&str]) -> CacheRequest {
    CacheRequest {
        positionals: positionals.iter().map(|p| p.to_string()).collect(),
        ..CacheRequest::default()
    }
}

/// `run_cache` with the reported root (`hooks.label`, else the cwd as the front end reports it).
fn run(
    request: &CacheRequest,
    cwd: &Path,
    env: &Env,
    now: i64,
) -> (Result<Envelope, ace_core::envelope::CliError>, String) {
    let mut hooks = hooks(true, 0);
    let result = run_cache(request, cwd, env, now, &mut hooks);
    let root = hooks.label.clone().unwrap_or_else(|| text(cwd));
    (result, root)
}

fn ok(request: &CacheRequest, cwd: &Path, env: &Env) -> Envelope {
    run(request, cwd, env, location::now_ms())
        .0
        .expect("cache ok")
}

fn usage_message(request: &CacheRequest, cwd: &Path, env: &Env) -> (String, String) {
    let (result, root) = run(request, cwd, env, location::now_ms());
    let error = result.expect_err("usage error");
    assert_eq!(error.code, ErrorCode::Usage, "{}", error.message);
    (error.message, root)
}

fn removed(envelope: &Envelope) -> Vec<String> {
    envelope.data["removed"]
        .as_array()
        .expect("removed")
        .iter()
        .map(|value| value.as_str().expect("path").to_string())
        .collect()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("read")).expect("json")
}

fn write_json(path: &Path, value: &Value) {
    std::fs::write(path, value.to_string()).expect("write json");
}

fn iso(ms: i64) -> String {
    // A round trip through `touch_root_metadata` gives the oracle's ISO form for any instant.
    let temp = Temp::new("iso");
    let location = location::IndexLocation {
        root: temp.path().to_path_buf(),
        db_path: temp.join("ace.db"),
        repo_local: false,
    };
    touch_root_metadata(&location, ms).expect("touch");
    read_json(&temp.join("root.json"))["lastUsedAt"]
        .as_str()
        .expect("iso")
        .to_string()
}

// ── index-location.test.mjs ─────────────────────────────────────

#[test]
fn platform_defaults_and_override_precedence() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("defaults");
    let root = temp.mkdir("source");
    temp.write("source/main.ts", "export function alpha() { return 1; }\n");
    let cwd = Path::new("/work");
    let home = Env {
        home: Some("/home/test".into()),
        ..Env::default()
    };
    assert_eq!(
        cache_directory(cwd, &home),
        Path::new("/home/test/.cache/ace/indexes")
    );
    let xdg = Env {
        xdg_cache_home: Some("/cache".into()),
        ..home.clone()
    };
    assert_eq!(cache_directory(cwd, &xdg), Path::new("/cache/ace/indexes"));

    std::fs::write(root.join(".ace.json"), r#"{"indexDir":"."}"#).expect("config");
    let local = index_location(&root, &root, &home).expect("repo-local");
    assert!(local.repo_local);
    assert_eq!(local.db_path, root.join(".ace.db"));
    let override_env = env_with_dir(&temp.join("override"));
    let overridden = index_location(&root, &root, &override_env).expect("override");
    assert!(!overridden.repo_local);
    assert_eq!(
        overridden.db_path,
        temp.join("override").join(root_key(&root)).join("ace.db")
    );
    assert!(!temp.join("override").exists(), "index_location is pure");

    std::fs::write(root.join(".ace.json"), r#"{"indexDir":"other"}"#).expect("config");
    let error = index_location(&root, &root, &home).expect_err("other");
    assert_eq!(
        error.message,
        ".ace.json: indexDir must be \".\" (repo-local mode)"
    );
    // B2: `cache clear` reports the usage error with the resolved root.
    let request = CacheRequest {
        root: Some(text(&root)),
        ..cache(&["clear"])
    };
    let (message, reported) = usage_message(&request, temp.path(), &override_env);
    assert_eq!(message, error.message);
    assert_eq!(reported, text(&root));
    // B3: `cache list` does not read `.ace.json`.
    ok(&cache(&["list"]), temp.path(), &override_env);

    std::fs::write(root.join(".ace.json"), "{broken").expect("config");
    assert!(
        !index_location(&root, &root, &home)
            .expect("broken")
            .repo_local
    );
    std::fs::write(root.join(".ace.json"), r#"{"indexDir":null}"#).expect("config");
    assert!(
        index_location(&root, &root, &home).is_err(),
        "B4: null is an error"
    );
}

#[test]
fn two_roots_differ_and_symlink_aliases_share_the_canonical_index() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("alias");
    let root = temp.mkdir("source");
    let other = temp.mkdir("other");
    assert_ne!(root_key(&root), root_key(&other));
    let alias = temp.join("alias");
    os::symlink(&root, &alias).expect("symlink");
    assert_eq!(root_key(&alias), root_key(&root));
    let env = env_with_dir(&temp.join("idx"));
    assert_eq!(
        index_location(&alias, temp.path(), &env)
            .expect("alias")
            .db_path,
        index_location(&root, temp.path(), &env)
            .expect("root")
            .db_path
    );
}

#[test]
fn ace_index_dir_in_a_repo_local_root_leaves_the_local_index_untouched() {
    // Replaces "repo-local mode and migration preserve linked vectors" (legacy move not ported).
    let temp = Temp::new("d5");
    let root = temp.mkdir("source");
    temp.write("source/l.ts", "export const l = 1;\n");
    std::fs::write(root.join(".ace.json"), r#"{"indexDir":"."}"#).expect("config");
    std::fs::write(root.join(".ace.db"), "local sentinel").expect("sentinel");
    std::fs::write(root.join(".ace-index.db"), "node sentinel").expect("sentinel");
    let env = env_with_dir(&temp.join("idx"));
    let summary = build(&root, &env);
    assert_eq!(summary.indexed, 1);
    assert!(
        temp.join("idx")
            .join(root_key(&root))
            .join("ace.db")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".ace.db")).expect("read"),
        "local sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".ace-index.db")).expect("read"),
        "node sentinel"
    );
}

#[test]
fn metadata_writes_at_most_hourly_and_list_counts_every_index_file() {
    let temp = Temp::new("hourly");
    let root = temp.mkdir("source");
    temp.write("source/main.ts", "export function alpha() { return 1; }\n");
    let env = env_with_dir(&temp.join("idx"));
    let location = locate_index(&root, temp.path(), &env).expect("location");
    let store = Store::open(&location.db_path).expect("open");
    let mut store = store;
    indexer::index_project_with(&root, &mut store, &mut NoHooks, &run_env(env.clone()).index)
        .expect("index");
    let metadata_path = temp.join("idx").join(root_key(&root)).join("root.json");
    let metadata = read_json(&metadata_path);
    let before = std::fs::read(&metadata_path).expect("read");
    let last_used = parse_iso(metadata["lastUsedAt"].as_str().expect("lastUsedAt"));
    touch_root_metadata(&location, last_used + 3_599_000).expect("touch");
    assert_eq!(std::fs::read(&metadata_path).expect("read"), before);

    let entries = list_cached_indexes(&temp.join("idx"), temp.path()).expect("list");
    assert_eq!(entries.len(), 1);
    let directory = temp.join("idx").join(root_key(&root));
    let size = |name: &str| std::fs::metadata(directory.join(name)).map_or(0, |m| m.len());
    assert!(size("ace.db-wal") > 0 || size("ace.db") > 0);
    // Decision (c): both builds' files and their -wal, -shm, -lock siblings.
    std::fs::write(directory.join("index.db"), "12345").expect("node db");
    std::fs::write(directory.join("index.db-wal"), "1234567").expect("node wal");
    let entries = list_cached_indexes(&temp.join("idx"), temp.path()).expect("list");
    let expected: u64 = [
        "ace.db",
        "ace.db-wal",
        "ace.db-shm",
        "ace.db-lock",
        "index.db",
        "index.db-wal",
    ]
    .iter()
    .map(|name| size(name))
    .sum();
    assert_eq!(entries[0].size_bytes, expected);
    assert!(entries[0].root_exists);
    assert_eq!(entries[0].index_path, directory.join("ace.db"));

    touch_root_metadata(&location, last_used + 3_600_000).expect("touch");
    let updated = read_json(&metadata_path);
    assert_eq!(updated["createdAt"], metadata["createdAt"]);
    assert_ne!(updated["lastUsedAt"], metadata["lastUsedAt"]);
    drop(store);
}

/// `Date.parse` of the ISO form `root.json` holds.
fn parse_iso(text: &str) -> i64 {
    // `prepare_index_location` with a fake root and the same instant must give the same text:
    // search the instant by bisection on the ISO string (ISO strings sort like their instants).
    let (mut low, mut high) = (0i64, 8_000_000_000_000i64);
    while low < high {
        let middle = low + (high - low) / 2;
        if iso(middle).as_str() < text {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}

#[test]
fn cache_prune_respects_age_removes_missing_roots_and_clear_selects_roots() {
    let temp = Temp::new("prune");
    let roots = [
        temp.mkdir("source"),
        temp.mkdir("old"),
        temp.mkdir("missing"),
    ];
    let idx = temp.join("idx");
    let env = env_with_dir(&idx);
    for root in &roots {
        std::fs::write(root.join("main.ts"), "export const x = 1;\n").expect("write");
        build(root, &env);
    }
    let old_metadata = idx.join(root_key(&roots[1])).join("root.json");
    let mut metadata = read_json(&old_metadata);
    metadata["lastUsedAt"] = Value::String(iso(location::now_ms() - 40 * 86_400_000));
    write_json(&old_metadata, &metadata);
    std::fs::remove_dir_all(&roots[2]).expect("remove root");

    let listed = ok(&cache(&["list"]), &roots[0], &env);
    assert_eq!(listed.data["indexes"].as_array().expect("indexes").len(), 3);
    let bad = CacheRequest {
        older_than: Some("bad".into()),
        ..cache(&["prune"])
    };
    usage_message(&bad, &roots[0], &env);
    let fifty = CacheRequest {
        older_than: Some("50d".into()),
        ..cache(&["prune"])
    };
    let pruned = ok(&fifty, &roots[0], &env);
    assert_eq!(
        removed(&pruned),
        vec![text(&idx.join(root_key(&roots[2])).join("ace.db"))],
        "P2: only the missing root"
    );
    assert_eq!(
        list_cached_indexes(&idx, temp.path()).expect("list").len(),
        2
    );
    let pruned = ok(&cache(&["prune"]), &roots[0], &env);
    assert_eq!(
        render_cache_text(&pruned.data),
        "Removed 1 cached index(es)."
    );
    let left: Vec<String> = list_cached_indexes(&idx, temp.path())
        .expect("list")
        .into_iter()
        .map(|entry| entry.root)
        .collect();
    assert_eq!(left, vec![text(&roots[0])]);

    // K8: `clear` with ACE_ROOT from another directory.
    let with_root = Env {
        ace_root: Some(text(&roots[0])),
        ..env.clone()
    };
    let (result, reported) = run(
        &cache(&["clear"]),
        temp.path(),
        &with_root,
        location::now_ms(),
    );
    let cleared = result.expect("clear");
    assert_eq!(reported, text(&roots[0]));
    assert_eq!(cleared.root, text(&roots[0]));
    assert_eq!(removed(&cleared).len(), 1);
    assert!(
        list_cached_indexes(&idx, temp.path())
            .expect("list")
            .is_empty()
    );

    for root in &roots[..2] {
        build(root, &env);
    }
    let all = CacheRequest {
        all: true,
        ..cache(&["clear"])
    };
    let cleared = ok(&all, temp.path(), &env);
    assert_eq!(removed(&cleared).len(), 2);
    assert!(
        list_cached_indexes(&idx, temp.path())
            .expect("list")
            .is_empty()
    );
}

#[test]
fn cache_clear_leaves_repo_local_indexes_untouched() {
    let temp = Temp::new("d4");
    let root = temp.mkdir("source");
    std::fs::write(root.join(".ace.json"), r#"{"indexDir":"."}"#).expect("config");
    std::fs::write(root.join(".ace.db"), "local").expect("local");
    std::fs::write(root.join(".ace.db-wal"), "wal").expect("wal");
    let env = Env {
        xdg_cache_home: Some(text(&temp.join("xdg"))),
        ..Env::default()
    };
    // A per-user cache directory left over for this root stays too (quirk).
    let leftover = index_directory(&root, temp.path(), &env);
    std::fs::create_dir_all(&leftover).expect("leftover");
    std::fs::write(leftover.join("ace.db"), "x").expect("db");
    write_json(
        &leftover.join("root.json"),
        &json!({"root": text(&root), "createdAt": "2026-01-01T00:00:00.000Z", "lastUsedAt": "2026-01-01T00:00:00.000Z"}),
    );
    let request = CacheRequest {
        root: Some(text(&root)),
        ..cache(&["clear"])
    };
    let cleared = ok(&request, temp.path(), &env);
    assert!(removed(&cleared).is_empty());
    assert_eq!(
        std::fs::read_to_string(root.join(".ace.db")).expect("read"),
        "local"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".ace.db-wal")).expect("read"),
        "wal"
    );
    assert!(leftover.join("ace.db").exists());
}

#[test]
fn a_legacy_root_index_prints_nothing_and_stays_byte_identical() {
    // Replaces "both indexes use cache with a single quiet-aware notice" (legacy not ported).
    let temp = Temp::new("legacy");
    let root = temp.mkdir("source");
    temp.write("source/x.ts", "export const x = 1;\n");
    let legacy = root.join(".ace-index.db");
    std::fs::write(&legacy, "sentinel").expect("legacy");
    let env = env_with_dir(&temp.join("idx"));
    for _ in 0..2 {
        let mut stderr = hooks(false, 60_000);
        let request = ace_core::request::Request {
            global: ace_core::request::GlobalOptions {
                json: true,
                quiet: false,
                root: Some(text(&root)),
            },
            command: ace_core::request::Command::Stats,
        };
        commands::run_with(
            &request,
            &root,
            &run_env(env.clone()),
            &ace_embed::DefaultLoader,
            &mut stderr,
        )
        .expect("stats");
        let printed: Vec<String> = lines(stderr)
            .into_iter()
            .filter(|line| !line.starts_with("[ace] indexed "))
            .collect();
        assert!(printed.is_empty(), "{printed:?}");
    }
    assert_eq!(std::fs::read_to_string(&legacy).expect("read"), "sentinel");
}

#[test]
fn indexing_works_with_a_read_only_source_directory() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("readonly");
    let root = temp.mkdir("source");
    temp.write("source/main.ts", "export function alpha() { return 1; }\n");
    os::set_mode(&root, 0o555).expect("chmod");
    let env = env_with_dir(&temp.join("idx"));
    let result = std::panic::catch_unwind(|| build(&root, &env).indexed);
    os::set_mode(&root, 0o755).expect("chmod");
    assert_eq!(result.expect("index"), 1);
    assert!(!root.join(".ace.db").exists());
}

// ── engine.test.mjs ──────────────────────────────────────────────

#[test]
fn empty_environment_paths_stay_relative_to_the_request_cwd() {
    let temp = Temp::new("emptyenv");
    let root = temp.mkdir("project");
    let explicit_empty = Env {
        home: Some(String::new()),
        ace_index_dir: Some(String::new()),
        ..Env::default()
    };
    let location = index_location(&root, temp.path(), &explicit_empty).expect("location");
    assert!(location.db_path.starts_with(temp.path()));
    assert!(!text(&location.db_path).contains("/.cache/"));
    assert_eq!(location.db_path, temp.join(&root_key(&root)).join("ace.db"));
    let empty_home = Env {
        home: Some(String::new()),
        ..Env::default()
    };
    let location = index_location(&root, temp.path(), &empty_home).expect("location");
    assert!(
        location
            .db_path
            .starts_with(temp.join(".cache/ace/indexes"))
    );
    // D2: a relative XDG_CACHE_HOME is resolved against the cwd (oracle; deviation `M25`
    // ignores it, `discovery_location.rs`).
    let xdg = Env {
        xdg_cache_home: Some("xdg".into()),
        ..Env::default()
    };
    assert_eq!(
        deviation::scoped(deviation::ALL, || cache_directory(temp.path(), &xdg)),
        temp.join("xdg/ace/indexes")
    );
}

#[test]
fn prepare_creates_the_directory_with_mode_0700_and_root_json() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("prepare");
    let root = temp.mkdir("source");
    let env = env_with_dir(&temp.join("idx"));
    let location = index_location(&root, temp.path(), &env).expect("location");
    assert!(!temp.join("idx").exists());
    prepare_index_location(&location, 1_794_314_096_789).expect("prepare");
    let directory = location.db_path.parent().expect("parent");
    let mode = os::mode_of(directory);
    assert_eq!(mode, 0o700);
    assert_eq!(
        std::fs::read_to_string(directory.join("root.json")).expect("root.json"),
        format!(
            "{{\n  \"root\": {},\n  \"createdAt\": \"2026-11-10T12:34:56.789Z\",\n  \"lastUsedAt\": \"2026-11-10T12:34:56.789Z\"\n}}\n",
            Value::String(text(&root))
        )
    );
    // Repo-local: nothing is created.
    std::fs::write(root.join(".ace.json"), r#"{"indexDir":"."}"#).expect("config");
    let local_env = Env {
        xdg_cache_home: Some(text(&temp.join("xdg"))),
        ..Env::default()
    };
    let local = index_location(&root, temp.path(), &local_env).expect("local");
    prepare_index_location(&local, 0).expect("prepare");
    assert!(!temp.join("xdg").exists());
    assert!(!root.join(".ace.db").exists());
}

// ── cache listing (L1, P1) ───────────────────────────────────────

fn write_dir(base: &Path, name: &str, root_json: Option<&str>, files: &[(&str, &str)]) -> PathBuf {
    let directory = base.join(name);
    std::fs::create_dir_all(&directory).expect("mkdir");
    if let Some(body) = root_json {
        std::fs::write(directory.join("root.json"), body).expect("root.json");
    }
    for (file, content) in files {
        std::fs::write(directory.join(file), content).expect("file");
    }
    directory
}

fn metadata_for(root: &Path) -> String {
    json!({"root": text(root), "createdAt": "2026-11-10T00:00:00.000Z", "lastUsedAt": "2026-11-10T00:00:00.000Z"}).to_string()
}

#[test]
fn listing_skips_incomplete_and_foreign_directories_and_sums_both_builds() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("l1");
    let base = temp.mkdir("idx");
    let root = temp.mkdir("b");
    let meta = metadata_for(&root);
    write_dir(&base, "0000000000000001", Some(&meta), &[]);
    write_dir(
        &base,
        "0000000000000002",
        Some(r#"{"root":5,"createdAt":"x","lastUsedAt":"y"}"#),
        &[("index.db", "x")],
    );
    let complete = write_dir(
        &base,
        "0000000000000003",
        Some(&meta),
        &[
            ("index.db", "12345"),
            ("index.db-wal", "1234567"),
            ("index.db-shm", "123"),
            ("ace.db", "1234567890"),
        ],
    );
    write_dir(
        &base,
        "0000000000000004",
        Some("{broken"),
        &[("ace.db", "x")],
    );
    write_dir(&base, "0000000000000005", Some("[1]"), &[("ace.db", "x")]);
    write_dir(&base, "ABCDEF0123456789", Some(&meta), &[("ace.db", "x")]);
    write_dir(&base, "notahash", Some(&meta), &[("ace.db", "x")]);
    write_dir(&base, "00000000000000000", Some(&meta), &[("ace.db", "x")]);
    std::fs::write(base.join("00000000000000ff"), "file").expect("file");
    os::symlink(&complete, base.join("00000000000000ee")).expect("symlink");
    let entries = list_cached_indexes(&base, temp.path()).expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].directory, complete);
    // Decision (c): 5 + 7 + 3 (index.db) + 10 (ace.db); the oracle counts 12.
    assert_eq!(entries[0].size_bytes, 25);
    assert_eq!(entries[0].index_path, complete.join("ace.db"));

    let env = env_with_dir(&base);
    let listed = ok(&cache(&["list"]), &root, &env);
    assert_eq!(listed.root, text(&root));
    assert_eq!(
        render_cache_text(&listed.data),
        format!(
            "{}\n  {}  25 bytes  last used 2026-11-10T00:00:00.000Z  root exists",
            text(&root),
            text(&complete.join("ace.db"))
        )
    );
}

#[test]
fn listing_keeps_root_json_key_order_and_appends_the_computed_fields() {
    let temp = Temp::new("p1");
    let base = temp.mkdir("idx");
    let root = temp.mkdir("a");
    let gone = temp.join("gone");
    write_dir(
        &base,
        "00000000000000a1",
        Some(&format!(
            r#"{{"extra":1,"root":{},"createdAt":"c","lastUsedAt":"garbage","sizeBytes":"kept place"}}"#,
            Value::String(text(&root))
        )),
        &[("ace.db", "abc")],
    );
    write_dir(
        &base,
        "00000000000000a2",
        Some(&format!(
            r#"{{"root":"first","createdAt":"c","lastUsedAt":"l","root":{}}}"#,
            Value::String(text(&gone))
        )),
        &[("index.db", "abcd")],
    );
    let envelope = ok(&cache(&["list"]), temp.path(), &env_with_dir(&base));
    let indexes = envelope.data["indexes"].as_array().expect("indexes");
    let keys = |value: &Value| -> Vec<String> {
        value.as_object().expect("object").keys().cloned().collect()
    };
    assert_eq!(
        keys(&indexes[0]),
        [
            "extra",
            "root",
            "createdAt",
            "lastUsedAt",
            "sizeBytes",
            "indexPath",
            "rootExists"
        ]
    );
    assert_eq!(indexes[0]["sizeBytes"], json!(3));
    assert_eq!(indexes[0]["rootExists"], json!(true));
    // Duplicate keys: last value, first position (`JSON.parse`).
    assert_eq!(
        keys(&indexes[1]),
        [
            "root",
            "createdAt",
            "lastUsedAt",
            "indexPath",
            "sizeBytes",
            "rootExists"
        ]
    );
    assert_eq!(indexes[1]["root"], json!(text(&gone)));
    assert_eq!(indexes[1]["rootExists"], json!(false));
    assert!(render_cache_text(&envelope.data).contains("last used garbage  root exists"));
}

#[test]
fn listing_ties_order_by_directory_and_root_exists_accepts_files() {
    let temp = Temp::new("ties");
    let base = temp.mkdir("idx");
    let file_root = temp.write("plain-file", "x");
    let meta = metadata_for(&file_root);
    write_dir(&base, "00000000000000c2", Some(&meta), &[("ace.db", "x")]);
    write_dir(&base, "00000000000000c1", Some(&meta), &[("ace.db", "x")]);
    write_dir(
        &base,
        "00000000000000b0",
        Some(&metadata_for(&temp.path().join("zzz-none"))),
        &[("ace.db", "x")],
    );
    let entries = list_cached_indexes(&base, temp.path()).expect("list");
    let names: Vec<String> = entries
        .iter()
        .map(|entry| {
            entry
                .directory
                .file_name()
                .expect("name")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        names,
        ["00000000000000c1", "00000000000000c2", "00000000000000b0"]
    );
    assert!(
        entries[0].root_exists,
        "a regular file counts as an existing root"
    );
    assert!(!entries[2].root_exists);
}

// ── clear --all (K4) and the working-directory guard ─────────────

/// Deviation `M17` (maint 1): `clear --all` leaves a hex directory holding none of `root.json`,
/// `ace.db` and `index.db`; K4's identifiable directories (`root.json` only, invalid or
/// incomplete `root.json`, index files only) are still removed.
#[test]
fn clear_all_skips_hex_directories_it_cannot_identify_m17() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("m17");
    let base = temp.mkdir("idx");
    let cwd = temp.mkdir("b");
    let notes = write_dir(&base, "0123456789abcdef", None, &[("notes.txt", "mine")]);
    let empty = write_dir(&base, "00000000000000e0", None, &[]);
    let make_identified = || {
        write_dir(&base, "0000000000000001", Some(&metadata_for(&cwd)), &[]);
        write_dir(&base, "0000000000000002", None, &[("index.db", "x")]);
        write_dir(&base, "0000000000000004", Some("not json"), &[]);
        write_dir(
            &base,
            "0000000000000005",
            None,
            &[("ace.db", "x"), ("x", "y")],
        );
    };
    make_identified();
    // A dangling `root.json` symlink still identifies the directory (lstat).
    let link = base.join("0000000000000006");
    std::fs::create_dir_all(&link).expect("mkdir");
    os::symlink(temp.join("nowhere"), link.join("root.json")).expect("symlink");
    let request = CacheRequest {
        all: true,
        ..cache(&["clear"])
    };
    let only = deviation::ALL & !Deviation::M17.bit();
    let ((result, _), fires) = deviation::capture(|| {
        deviation::scoped(only, || {
            run(&request, &cwd, &env_with_dir(&base), location::now_ms())
        })
    });
    assert_eq!(
        removed(&result.expect("clear --all")),
        [
            "0000000000000001",
            "0000000000000002",
            "0000000000000004",
            "0000000000000005",
            "0000000000000006"
        ]
        .iter()
        .map(|name| text(&base.join(name).join("ace.db")))
        .collect::<Vec<_>>()
    );
    assert_eq!(
        std::fs::read_to_string(notes.join("notes.txt")).expect("kept"),
        "mine"
    );
    assert!(empty.is_dir());
    assert_eq!(fires, [(Deviation::M17, "-".to_string())]);

    // The oracle removes every 16-hex directory.
    make_identified();
    let (result, _) = deviation::scoped(deviation::ALL, || {
        run(&request, &cwd, &env_with_dir(&base), location::now_ms())
    });
    assert_eq!(
        removed(&result.expect("clear --all")),
        [
            "0000000000000001",
            "0000000000000002",
            "0000000000000004",
            "0000000000000005",
            "00000000000000e0",
            "0123456789abcdef"
        ]
        .iter()
        .map(|name| text(&base.join(name).join("ace.db")))
        .collect::<Vec<_>>()
    );
    assert!(!notes.exists());
}

/// Deviation `M28` (maint 12): an unparseable `lastUsedAt` counts as older than any cutoff, so
/// prune removes it (the oracle never does, P4); parseable dates follow the cutoff as before.
#[test]
fn prune_removes_unparseable_last_used_at_m28() {
    let temp = Temp::new("m28");
    let base = temp.mkdir("idx");
    let root = temp.mkdir("r");
    let now = 1_794_314_096_789i64;
    let entry = |name: &str, last_used: &str| {
        write_dir(
            &base,
            name,
            Some(
                &json!({"root": text(&root), "createdAt": "c", "lastUsedAt": last_used})
                    .to_string(),
            ),
            &[("ace.db", "x")],
        )
    };
    let fresh = entry("00000000000000f1", &iso(now - 86_400_000));
    let garbage = entry("00000000000000f2", "garbage");
    let only = deviation::ALL & !Deviation::M28.bit();
    let prune = |older_than: Option<&str>| {
        let request = CacheRequest {
            older_than: older_than.map(str::to_string),
            ..cache(&["prune"])
        };
        deviation::capture(|| {
            deviation::scoped(only, || {
                run(&request, temp.path(), &env_with_dir(&base), now)
                    .0
                    .expect("prune")
            })
        })
    };
    // The oracle keeps the unparseable entry.
    let request = cache(&["prune"]);
    let (oracle, _) = deviation::scoped(deviation::ALL, || {
        run(&request, temp.path(), &env_with_dir(&base), now)
    });
    assert!(removed(&oracle.expect("prune")).is_empty());
    assert!(garbage.exists());

    let (envelope, fires) = prune(Some("9007199254740991d"));
    assert_eq!(removed(&envelope), [text(&garbage.join("ace.db"))]);
    assert_eq!(
        render_cache_text(&envelope.data),
        "Removed 1 cached index(es)."
    );
    assert_eq!(fires, [(Deviation::M28, "-".to_string())]);
    assert!(!garbage.exists());
    assert!(fresh.exists());
    // Nothing left to select by this rule: no fire.
    let (envelope, fires) = prune(None);
    assert!(removed(&envelope).is_empty());
    assert!(fires.is_empty());
}

/// Deviation `M23` (maint 7, owner decision A2): `cache clear` for a repo-local root warns that
/// `<root>/.ace.db` is not managed by `ace cache` and deletes nothing. The oracle (D4) is silent.
#[test]
fn cache_clear_in_a_repo_local_root_warns_m23() {
    let temp = Temp::new("m23");
    let root = temp.mkdir("source");
    std::fs::write(root.join(".ace.json"), r#"{"indexDir":"."}"#).expect("config");
    std::fs::write(root.join(".ace.db"), "local").expect("local");
    let env = Env {
        xdg_cache_home: Some(text(&temp.join("xdg"))),
        ..Env::default()
    };
    let request = CacheRequest {
        root: Some(text(&root)),
        ..cache(&["clear"])
    };
    let only = deviation::ALL & !Deviation::M23.bit();
    let ((result, reported), fires) = deviation::capture(|| {
        deviation::scoped(only, || {
            run(&request, temp.path(), &env, location::now_ms())
        })
    });
    let envelope = result.expect("clear");
    assert_eq!(reported, text(&root));
    assert!(removed(&envelope).is_empty());
    assert_eq!(
        envelope.warnings,
        [format!(
            "Repo-local index {} is not managed by ace cache; delete it to rebuild.",
            text(&root.join(".ace.db"))
        )]
    );
    assert_eq!(
        render_cache_text(&envelope.data),
        "Removed 0 cached index(es)."
    );
    assert_eq!(fires, [(Deviation::M23, "-".to_string())]);
    assert_eq!(
        std::fs::read_to_string(root.join(".ace.db")).expect("read"),
        "local"
    );
    // The oracle: no warning.
    let (oracle, _) = deviation::scoped(deviation::ALL, || {
        run(&request, temp.path(), &env, location::now_ms())
    });
    assert!(oracle.expect("clear").warnings.is_empty());
    // A per-user root is not affected.
    let plain = temp.mkdir("plain");
    let request = CacheRequest {
        root: Some(text(&plain)),
        ..cache(&["clear"])
    };
    let ((result, _), fires) = deviation::capture(|| {
        deviation::scoped(only, || {
            run(&request, temp.path(), &env, location::now_ms())
        })
    });
    assert!(result.expect("clear").warnings.is_empty());
    assert!(fires.is_empty());
}

#[test]
fn clear_all_removes_every_hex_directory_and_nothing_else() {
    if !os::UNIX_SEMANTICS {
        return;
    }
    let temp = Temp::new("k4");
    let base = temp.mkdir("idx");
    let cwd = temp.mkdir("b");
    let outside = temp.mkdir("outside");
    std::fs::write(outside.join("keep"), "keep").expect("keep");
    write_dir(&base, "0000000000000001", Some(&metadata_for(&cwd)), &[]);
    write_dir(&base, "0000000000000002", None, &[("index.db", "x")]);
    write_dir(
        &base,
        "0000000000000003",
        Some(&metadata_for(&cwd)),
        &[("ace.db", "x"), ("ace.db-lock", "")],
    );
    write_dir(&base, "ABCDEF0123456789", None, &[]);
    write_dir(&base, "notahash", None, &[]);
    std::fs::write(base.join("00000000000000ff"), "file").expect("file");
    os::symlink(&outside, base.join("00000000000000ee")).expect("symlink");
    let request = CacheRequest {
        all: true,
        ..cache(&["clear"])
    };
    let (result, reported) = run(&request, &cwd, &env_with_dir(&base), location::now_ms());
    let envelope = result.expect("clear --all");
    assert_eq!(reported, text(&cwd));
    assert_eq!(
        removed(&envelope),
        ["0000000000000001", "0000000000000002", "0000000000000003"]
            .iter()
            .map(|name| text(&base.join(name).join("ace.db")))
            .collect::<Vec<_>>()
    );
    for kept in [
        "ABCDEF0123456789",
        "notahash",
        "00000000000000ff",
        "00000000000000ee",
    ] {
        assert!(base.join(kept).symlink_metadata().is_ok(), "{kept} kept");
    }
    assert_eq!(
        std::fs::read_to_string(outside.join("keep")).expect("keep"),
        "keep"
    );
    // K5: nothing left.
    let again = ok(&request, &cwd, &env_with_dir(&base));
    assert_eq!(
        render_cache_text(&again.data),
        "Removed 0 cached index(es)."
    );
    assert!(
        clear_all_cached_indexes(&temp.join("missing"))
            .expect("missing")
            .is_empty()
    );
}

#[test]
fn an_empty_ace_index_dir_never_removes_directories_from_the_working_directory() {
    // Deviation (a): the oracle deletes every 16-hex directory of the cwd here.
    let temp = Temp::new("cwdguard");
    let cwd = temp.mkdir("work");
    let root = temp.mkdir("work/project");
    std::fs::write(root.join("a.ts"), "export const a = 1;\n").expect("write");
    let env = Env {
        ace_index_dir: Some(String::new()),
        ace_root: Some(text(&root)),
        ..Env::default()
    };
    // E1: commands still put the index in the cwd.
    let location = locate_index(&root, &cwd, &env).expect("location");
    assert_eq!(location.db_path, cwd.join(root_key(&root)).join("ace.db"));
    std::fs::write(&location.db_path, "db").expect("db");
    write_dir(&cwd, "00000000000000aa", None, &[("data", "user data")]);
    let listed = ok(&cache(&["list"]), &cwd, &env);
    assert_eq!(listed.data["indexes"].as_array().expect("indexes").len(), 1);
    for request in [
        CacheRequest {
            all: true,
            ..cache(&["clear"])
        },
        cache(&["clear"]),
        cache(&["prune"]),
        CacheRequest {
            older_than: Some("0d".into()),
            ..cache(&["prune"])
        },
    ] {
        let (message, _) = usage_message(&request, &cwd, &env);
        assert_eq!(message, CWD_BASE_REFUSAL);
    }
    assert!(cwd.join("00000000000000aa/data").exists());
    assert!(location.db_path.exists());
    // Naming the directory explicitly is allowed.
    let explicit = Env {
        ace_index_dir: Some(".".into()),
        ..env.clone()
    };
    let cleared = ok(&cache(&["clear"]), &cwd, &explicit);
    assert_eq!(removed(&cleared), vec![text(&location.db_path)]);
    assert!(cwd.join("00000000000000aa/data").exists());
}

// ── prune cutoff ─────────────────────────────────────────────────

#[test]
fn prune_cutoff_is_strictly_less_than_now_minus_n_days() {
    // The oracle keeps an unparseable `lastUsedAt` (deviation `M28` prunes it, tested below).
    deviation::scoped(deviation::ALL, prune_cutoff_oracle);
}

fn prune_cutoff_oracle() {
    let temp = Temp::new("cutoff");
    let base = temp.mkdir("idx");
    let root = temp.mkdir("r");
    let now = 1_794_314_096_789i64;
    let entry = |name: &str, last_used: &str| {
        write_dir(
            &base,
            name,
            Some(
                &json!({"root": text(&root), "createdAt": "c", "lastUsedAt": last_used})
                    .to_string(),
            ),
            &[("ace.db", "x")],
        )
    };
    let at_cutoff = entry("00000000000000d1", &iso(now - 2 * 86_400_000));
    let before_cutoff = entry("00000000000000d2", &iso(now - 2 * 86_400_000 - 1));
    let garbage = entry("00000000000000d3", "garbage");
    let offset = entry("00000000000000d4", "2026-11-08T13:34:56.788+01:00");
    let request = CacheRequest {
        older_than: Some("2d".into()),
        ..cache(&["prune"])
    };
    let (result, _) = run(&request, temp.path(), &env_with_dir(&base), now);
    let envelope = result.expect("prune");
    assert_eq!(
        removed(&envelope),
        vec![
            text(&before_cutoff.join("ace.db")),
            text(&offset.join("ace.db"))
        ]
    );
    assert!(at_cutoff.exists());
    assert!(
        garbage.exists(),
        "P4: an unparseable lastUsedAt is never pruned for age"
    );
    // K11: `0d` removes everything used before now.
    let zero = CacheRequest {
        older_than: Some("0d".into()),
        ..cache(&["prune"])
    };
    let (result, _) = run(&zero, temp.path(), &env_with_dir(&base), now);
    assert_eq!(removed(&result.expect("prune")).len(), 1);
    assert!(garbage.exists());
}

// ── cache validation (U1-U15, K9-K10, I1) ────────────────────────

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
fn cache_usage_errors_follow_the_oracle_order_and_messages() {
    let temp = Temp::new("usage");
    let cwd = temp.mkdir("cwd");
    let env = env_with_dir(&temp.join("idx"));
    let cases: Vec<(CacheRequest, &str)> = vec![
        (cache(&[]), CACHE_USAGE),
        (cache(&["bogus"]), CACHE_USAGE),
        (cache(&[""]), CACHE_USAGE),
        (cache(&["list", "extra"]), CACHE_USAGE),
        (
            CacheRequest {
                all: true,
                ..cache(&["bogus"])
            },
            CACHE_USAGE,
        ),
        (
            CacheRequest {
                all: true,
                ..cache(&["list"])
            },
            "--all is only valid for cache clear, without --root",
        ),
        (
            CacheRequest {
                all: true,
                root: Some("/x".into()),
                older_than: Some("bad".into()),
                ..cache(&["clear"])
            },
            "--all is only valid for cache clear, without --root",
        ),
        (
            CacheRequest {
                older_than: Some("3d".into()),
                ..cache(&["list"])
            },
            "--older-than requires a non-negative integer followed by d, for cache prune",
        ),
        (
            CacheRequest {
                older_than: Some("bad".into()),
                ..cache(&["prune"])
            },
            "--older-than requires a non-negative integer followed by d, for cache prune",
        ),
        (
            CacheRequest {
                older_than: Some(String::new()),
                ..cache(&["prune"])
            },
            "--older-than requires a non-negative integer followed by d, for cache prune",
        ),
        (
            CacheRequest {
                older_than: Some("1.5d".into()),
                ..cache(&["prune"])
            },
            "--older-than requires a non-negative integer followed by d, for cache prune",
        ),
        (
            CacheRequest {
                older_than: Some("99999999999999999d".into()),
                ..cache(&["prune"])
            },
            "--older-than requires a non-negative integer followed by d, for cache prune",
        ),
    ];
    for (request, expected) in cases {
        let (message, root) = usage_message(&request, &cwd, &env);
        assert_eq!(message, expected, "{request:?}");
        assert_eq!(root, text(&cwd), "usage errors report the cwd");
    }
    // U12 / K9: root resolution errors still report the cwd.
    let missing = text(&temp.join("nope"));
    let request = CacheRequest {
        root: Some(missing.clone()),
        ..cache(&["clear"])
    };
    let (message, root) = usage_message(&request, &cwd, &env);
    assert_eq!(message, format!("--root does not exist: {missing}"));
    assert_eq!(root, text(&cwd));
    let bad_root = Env {
        ace_root: Some(missing.clone()),
        ..env.clone()
    };
    let (message, _) = usage_message(&cache(&["clear"]), &cwd, &bad_root);
    assert_eq!(message, format!("ACE_ROOT does not exist: {missing}"));
    // U11 / K10 / U13: list ignores --root and ACE_ROOT; `--all=false` is not `--all`.
    for request in [
        CacheRequest {
            root: Some(missing.clone()),
            ..cache(&["list"])
        },
        cache(&["list"]),
    ] {
        let envelope = run(&request, &cwd, &bad_root, 0).0.expect("list");
        assert_eq!(envelope.root, text(&cwd));
        assert_eq!(
            envelope.data,
            json!({"action": "list", "indexes": [], "removed": []})
        );
    }
    // K12: leading zeros are fine.
    let zeros = CacheRequest {
        older_than: Some("007d".into()),
        ..cache(&["prune"])
    };
    ok(&zeros, &cwd, &env);
}

#[test]
fn a_missing_base_lists_nothing_and_a_file_base_is_internal() {
    let temp = Temp::new("base");
    let cwd = temp.mkdir("cwd");
    let missing = env_with_dir(&temp.join("missing"));
    // K6 / K7.
    let listed = ok(&cache(&["list"]), &cwd, &missing);
    assert_eq!(render_cache_text(&listed.data), "");
    assert_eq!(listed.stats, json!({}));
    assert!(removed(&ok(&cache(&["prune"]), &cwd, &missing)).is_empty());
    let all = CacheRequest {
        all: true,
        ..cache(&["clear"])
    };
    assert!(removed(&ok(&all, &cwd, &missing)).is_empty());
    assert!(
        !temp.join("missing").exists(),
        "cache never creates the base"
    );
    // I1: the base is a regular file.
    let file = temp.write("basefile", "x");
    let (result, root) = run(&cache(&["list"]), &cwd, &env_with_dir(&file), 0);
    let error = result.expect_err("internal");
    assert_eq!(error.code, ErrorCode::Internal);
    assert_eq!(root, text(&cwd));
}

// ── reindex (R1-R8, S1, S7) ──────────────────────────────────────

#[test]
fn reindex_builds_once_and_reports_the_first_pass_line() {
    let temp = Temp::new("reindex");
    let root = temp.mkdir("a");
    std::fs::write(root.join("a1.ts"), "export const a1 = 1;\n").expect("write");
    std::fs::write(root.join("a2.ts"), "export const a2 = 2;\n").expect("write");
    let env = env_with_dir(&temp.join("idx"));

    // R1 + R5: cold root, interval 0.
    let mut stderr = hooks(false, 0);
    let envelope = reindex(&root, &env, &mut stderr);
    assert_eq!(envelope.command, "reindex");
    assert_eq!(envelope.root, text(&root));
    assert_eq!(envelope.data["indexed"], json!(2));
    assert!(envelope.data["elapsedMs"].is_u64());
    assert_eq!(envelope.stats, json!({}));
    let label = text(&root);
    assert_eq!(
        lines(stderr)
            .iter()
            .map(|line| mask_ms(line))
            .collect::<Vec<_>>(),
        vec![
            format!("[ace] indexing {label}: 0/2 files\u{2026}"),
            format!("[ace] indexing {label}: 1/2 files\u{2026}"),
            "[ace] indexed 2 files (0 cached) in Tms".to_string(),
        ]
    );
    let mut data = envelope.data.clone();
    data["elapsedMs"] = json!(4);
    assert_eq!(
        render_reindex_text(&data),
        "Reindexed 2 files in 4ms. Cache saved."
    );

    // R2: warm root, nothing changed: no indexed line.
    let mut stderr = hooks(false, 60_000);
    let envelope = reindex(&root, &env, &mut stderr);
    assert_eq!(envelope.data["indexed"], json!(2));
    assert!(lines(stderr).is_empty());

    // S7-shaped: one file added: the line counts it and the rows before.
    std::fs::write(root.join("a3.ts"), "export const a3 = 3;\n").expect("write");
    let mut stderr = hooks(false, 60_000);
    let envelope = reindex(&root, &env, &mut stderr);
    assert_eq!(envelope.data["indexed"], json!(3));
    assert_eq!(
        lines(stderr)
            .iter()
            .map(|line| mask_ms(line))
            .collect::<Vec<_>>(),
        vec!["[ace] indexed 1 files (2 cached) in Tms".to_string()]
    );

    // R4: --quiet prints nothing at all.
    std::fs::write(root.join("a4.ts"), "export const a4 = 4;\n").expect("write");
    let mut stderr = hooks(true, 0);
    reindex(&root, &env, &mut stderr);
    assert!(lines(stderr).is_empty());

    // R7.
    let error = cmd_reindex(
        &ReindexRequest {
            root: Some(text(&temp.join("nope"))),
        },
        temp.path(),
        &run_env(env.clone()),
        &mut NoHooks,
    )
    .expect_err("missing root");
    assert_eq!(error.code, ErrorCode::Usage);
    assert_eq!(
        error.message,
        format!("--root does not exist: {}", text(&temp.join("nope")))
    );

    // R8: empty root.
    let empty = temp.mkdir("empty");
    assert_eq!(
        reindex(&empty, &env, &mut NoHooks).data["indexed"],
        json!(0)
    );
}

#[test]
fn reindex_rewrites_every_row_and_drops_files_that_became_unindexable() {
    let temp = Temp::new("rebuild");
    let root = temp.mkdir("r");
    std::fs::write(root.join("keep.ts"), "export function keep() {}\n").expect("write");
    let doomed = root.join("doomed.ts");
    std::fs::write(&doomed, "export function doomed() {}\n").expect("write");
    let env = env_with_dir(&temp.join("idx"));
    assert_eq!(build(&root, &env).indexed, 2);
    let location = locate_index(&root, &root, &env).expect("location");
    let reference = {
        let store = Store::open(&location.db_path).expect("open");
        store.get_meta("macroRules").expect("meta")
    };
    // Same size and mtime, binary content: a normal run would not even read it.
    let metadata = std::fs::metadata(&doomed).expect("meta");
    let mut bytes = std::fs::read(&doomed).expect("read");
    bytes[0] = 0;
    std::fs::write(&doomed, &bytes).expect("write");
    std::fs::File::options()
        .write(true)
        .open(&doomed)
        .expect("open")
        .set_modified(metadata.modified().expect("mtime"))
        .expect("set mtime");
    assert_eq!(
        build(&root, &env).indexed,
        0,
        "the normal run skips it by stamp"
    );
    let envelope = reindex(&root, &env, &mut NoHooks);
    assert_eq!(envelope.data["indexed"], json!(1));
    let store = Store::open(&location.db_path).expect("open");
    let rows: Vec<String> = store
        .all_files()
        .expect("files")
        .into_iter()
        .map(|row| row.relative_path)
        .collect();
    assert_eq!(rows, vec!["keep.ts".to_string()]);
    assert_eq!(
        store.get_meta("macroRules").expect("meta"),
        reference,
        "meta rows survive"
    );
}

#[test]
fn rebuild_mode_reports_changed_files_and_keeps_old_rows_visible_until_commit() {
    let temp = Temp::new("visible");
    let root = temp.mkdir("r");
    for i in 0..5 {
        std::fs::write(
            root.join(format!("f{i}.ts")),
            format!("export const f{i} = {i};\n"),
        )
        .expect("write");
    }
    let env = env_with_dir(&temp.join("idx"));
    build(&root, &env);
    let location = locate_index(&root, &root, &env).expect("location");
    let reader = Store::open(&location.db_path).expect("reader");

    struct Watch<'a> {
        reader: &'a Store,
        seen: Vec<usize>,
    }
    impl IndexHooks for Watch<'_> {
        fn progress(&mut self, _done: usize, _total: usize) {
            self.seen.push(self.reader.all_files().expect("read").len());
        }
        fn writer_wait(&mut self) {}
    }
    let mut writer = Store::open(&location.db_path).expect("writer");
    let mut watch = Watch {
        reader: &reader,
        seen: Vec::new(),
    };
    let summary = indexer::index_project_mode(
        &root,
        &mut writer,
        &mut watch,
        &run_env(env.clone()).index,
        IndexMode::Rebuild,
    )
    .expect("rebuild");
    assert_eq!(
        watch.seen,
        vec![5; 5],
        "readers see the old index during the rebuild"
    );
    assert_eq!(summary.indexed, 5);
    assert_eq!(summary.changed, 0);
    assert_eq!(summary.cached, 5);
    assert_eq!(reader.all_files().expect("read").len(), 5);
}

#[test]
fn concurrent_rebuilds_wait_for_the_writer_lock_and_both_report_every_file() {
    let temp = Temp::new("concurrent");
    let root = temp.mkdir("r");
    for i in 0..30 {
        std::fs::write(
            root.join(format!("f{i:02}.ts")),
            format!("export const f{i} = {i};\n"),
        )
        .expect("write");
    }
    let env = env_with_dir(&temp.join("idx"));
    build(&root, &env);
    let location = locate_index(&root, &root, &env).expect("location");
    let holder = Store::open(&location.db_path).expect("holder");
    let lock = holder.lock_writer(&mut || {}).expect("lock");

    struct Signal(mpsc::Sender<()>);
    impl IndexHooks for Signal {
        fn progress(&mut self, _done: usize, _total: usize) {}
        fn writer_wait(&mut self) {
            let _ = self.0.send(());
        }
    }
    let (sender, waited) = mpsc::channel();
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let (root, env, sender) = (root.clone(), env.clone(), sender.clone());
            std::thread::spawn(move || {
                let mut hooks = Signal(sender);
                reindex(&root, &env, &mut hooks).data["indexed"].clone()
            })
        })
        .collect();
    for _ in 0..2 {
        waited
            .recv_timeout(Duration::from_secs(30))
            .expect("each rebuild waits for the held lock");
    }
    drop(lock);
    for worker in workers {
        assert_eq!(worker.join().expect("thread"), json!(30));
    }
}

#[test]
fn trace_mode_names_the_rebuild() {
    let temp = Temp::new("trace");
    let root = temp.mkdir("r");
    std::fs::write(root.join("a.ts"), "export const a = 1;\n").expect("write");
    let env = env_with_dir(&temp.join("idx"));
    let mut run = run_env(env.clone());
    run.index.trace = true;
    let mut stderr = hooks(true, 0);
    cmd_reindex(
        &ReindexRequest {
            root: Some(text(&root)),
        },
        &root,
        &run,
        &mut stderr,
    )
    .expect("reindex");
    let printed = lines(stderr);
    assert_eq!(
        printed.len(),
        1,
        "the trace line is not suppressed by --quiet"
    );
    let trace: Value = serde_json::from_str(&printed[0]).expect("trace json");
    assert_eq!(trace["mode"], json!("rebuild"));
    assert_eq!(trace["indexed"], json!(1));
    for stage in [
        "discover",
        "stat_sweep",
        "macro_rules",
        "read_hash",
        "parse_extract",
        "load_rows",
        "build_indexes",
        "commit",
    ] {
        assert!(trace[stage].is_number(), "{stage}");
    }
}

#[test]
fn reindex_leaves_the_same_index_as_a_fresh_build() {
    // tests/cli.test.mjs "ace reindex fully rebuilds stale cached symbols", engine half.
    let temp = Temp::new("fresh");
    let root = temp.mkdir("r");
    std::fs::write(
        root.join("builtins.js"),
        "Array.prototype.sum = function sum() { return 0; };\n",
    )
    .expect("write");
    std::fs::write(root.join("w.ts"), "export class W { draw() {} }\n").expect("write");
    let env = env_with_dir(&temp.join("idx"));
    build(&root, &env);
    let request = ace_core::request::Request {
        global: ace_core::request::GlobalOptions {
            json: true,
            quiet: true,
            root: Some(text(&root)),
        },
        command: ace_core::request::Command::DumpIndex,
    };
    let before =
        commands::dump_index(&request, &root, &run_env(env.clone()), &mut NoHooks).expect("dump");
    let envelope = reindex(&root, &env, &mut NoHooks);
    assert_eq!(envelope.data["indexed"], json!(2));
    let after =
        commands::dump_index(&request, &root, &run_env(env.clone()), &mut NoHooks).expect("dump");
    assert_eq!(before, after);
    assert!(after.contains("\"name\":\"sum\""));
}

// ── stderr lines (S1-S6, T1) ─────────────────────────────────────

#[test]
fn progress_interval_uses_javascript_number() {
    let ms = |value: Option<&str>| progress_interval(value, 5000.0).as_secs_f64() * 1000.0;
    assert_eq!(ms(None), 5000.0);
    assert_eq!(ms(Some("")), 0.0, "S3");
    assert_eq!(ms(Some("0")), 0.0);
    assert_eq!(ms(Some("0x0")), 0.0, "S4");
    assert!((ms(Some("0x10")) - 16.0).abs() < 1e-9);
    assert!((ms(Some(" 100 ")) - 100.0).abs() < 1e-9);
    assert_eq!(ms(Some("abc")), 5000.0, "S5");
    assert_eq!(ms(Some("Infinity")), 5000.0);
    assert_eq!(ms(Some("-1")), 5000.0);
    assert_eq!(ms(Some("1e400")), 5000.0);
    assert_eq!(
        progress_interval(Some("x"), 2000.0),
        Duration::from_millis(2000)
    );
    assert!(progress_interval(Some("1e300"), 5000.0) > Duration::from_secs(1 << 40));
}

#[test]
fn stderr_hooks_throttle_and_respect_quiet() {
    let summary = IndexSummary {
        indexed: 3,
        cached: 1,
        elapsed_ms: 68,
        ..IndexSummary::default()
    };
    let mut every = hooks(false, 0);
    every.root(Path::new("/tmp/m1/maint/a"));
    every.progress(0, 3);
    every.progress(1, 3);
    every.indexed(&summary);
    every.indexed(&IndexSummary::default());
    every.writer_wait();
    assert_eq!(
        lines(every),
        vec![
            "[ace] indexing /tmp/m1/maint/a: 0/3 files\u{2026}",
            "[ace] indexing /tmp/m1/maint/a: 1/3 files\u{2026}",
            "[ace] indexed 3 files (1 cached) in 68ms",
            "[ace] another ace process is updating this index; waiting for it to finish",
        ]
    );
    let mut throttled = hooks(false, 60_000);
    for done in 0..100 {
        throttled.progress(done, 100);
    }
    assert!(
        lines(throttled).is_empty(),
        "nothing before the interval has passed"
    );
    let mut timed = hooks(false, 30);
    std::thread::sleep(Duration::from_millis(40));
    timed.progress(0, 2);
    timed.progress(1, 2);
    assert_eq!(lines(timed).len(), 1, "one line per interval");
    let mut quiet = hooks(true, 0);
    quiet.progress(0, 1);
    quiet.indexed(&summary);
    quiet.writer_wait();
    quiet.trace("{\"trace\":1}");
    assert_eq!(lines(quiet), vec!["{\"trace\":1}"]);
}
