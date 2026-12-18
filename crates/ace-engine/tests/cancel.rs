//! Stopping work: a cancelled index run or embed leaves a consistent index, a terminated model call
//! ends the embed, and a wait for another process's writer lock is visible, proceeds on release
//! and stops when cancelled. Temporary directories only.
#![expect(
    clippy::disallowed_methods,
    reason = "the lock-holding child takes its paths from the environment"
)]

use ace_core::envelope::ErrorCode;
use ace_core::request::{Command, GlobalOptions, Request};
use ace_core::work::WorkToken;
use ace_embed::fake::FakeEmbedder;
use ace_embed::{EmbedError, Embedder};
use ace_engine::commands::{self, RunEnv};
use ace_engine::embed::{EmbedOptions, embed_project_with};
use ace_engine::indexer::{
    self, IndexHooks, IndexMode, IndexOptions, LockWaitReport, NoHooks, StderrHooks,
};
use ace_engine::location::{self, Env};
use ace_store::Store;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A fresh directory, removed on drop (canonical path).
struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Temp {
        let path = ace_engine::platform::canonicalize(&std::env::temp_dir())
            .expect("canonical temp dir")
            .join(format!(
                "cancel-{label}-{}-{}",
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
    fn write(&self, relative: &str, content: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write");
        // A later mtime, so an incremental run sees the change.
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
            .expect("mtime");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_env(index_dir: &Path) -> RunEnv {
    RunEnv {
        env: Env {
            ace_index_dir: Some(index_dir.to_string_lossy().into_owned()),
            ..Env::default()
        },
        index: IndexOptions {
            threads: 2,
            trace: false,
            no_gitignore: true,
            global_ignore: None,
        },
        embed: Default::default(),
    }
}

fn db_path(root: &Path, env: &RunEnv) -> PathBuf {
    location::locate_index(root, root, &env.env)
        .expect("location")
        .db_path
}

fn open_store(root: &Path, env: &RunEnv) -> Store {
    Store::open(&db_path(root, env)).expect("open store")
}

/// The whole index as `debug dump-index` prints it (no timestamps).
fn dump(root: &Path, env: &RunEnv) -> String {
    let request = Request {
        global: GlobalOptions {
            json: true,
            quiet: true,
            root: Some(root.to_string_lossy().into_owned()),
        },
        command: Command::DumpIndex,
    };
    commands::dump_index(&request, root, env, &mut NoHooks).expect("dump-index")
}

fn integrity(root: &Path, env: &RunEnv) -> String {
    let raw = rusqlite::Connection::open(db_path(root, env)).expect("raw open");
    raw.query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("integrity_check")
}

/// `files` TypeScript files of three functions each.
fn tree(root: &Temp, files: usize, tag: &str) {
    for i in 0..files {
        root.write(
            &format!("src/f{i:03}.ts"),
            &format!(
                "/** First {tag} {i}. */\nexport function first{i}() {{ return {i}; }}\n\
                 export function second{i}(x: number) {{ return x + {i}; }}\n\
                 export const third{i} = (s: string) => s + \"{tag}\";\n"
            ),
        );
    }
}

/// Hooks that cancel their token before file `at` and record lines.
struct CancelAt {
    token: WorkToken,
    at: usize,
    files_seen: usize,
}

impl IndexHooks for CancelAt {
    fn progress(&mut self, done: usize, _total: usize) {
        self.files_seen = self.files_seen.max(done + 1);
        if done + 1 == self.at {
            self.token.cancel();
        }
    }
    fn writer_wait(&mut self, _report: &LockWaitReport) {}
    fn token(&self) -> Option<&WorkToken> {
        Some(&self.token)
    }
}

fn cancel_at(at: usize) -> CancelAt {
    CancelAt {
        token: WorkToken::new(),
        at,
        files_seen: 0,
    }
}

// ── index ──────────────────────────────────────────────────────────

#[test]
fn cancelled_rebuild_keeps_the_previous_index() {
    let root = Temp::new("rebuild");
    tree(&root, 40, "old");
    let idx = Temp::new("rebuild-idx");
    let env = run_env(idx.path());
    dump(root.path(), &env);
    tree(&root, 40, "new");

    let mut store = open_store(root.path(), &env);
    let mut hooks = cancel_at(10);
    let error = indexer::index_project_mode(
        root.path(),
        &mut store,
        &mut hooks,
        &env.index,
        IndexMode::Rebuild,
    )
    .expect_err("cancelled");
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert_eq!(error.code.exit_code(), 130);
    assert!(hooks.files_seen < 40, "stopped early: {}", hooks.files_seen);
    drop(store);

    // The bulk transaction rolled back: the index is the one before, whole.
    assert_eq!(integrity(root.path(), &env), "ok");
    let store = open_store(root.path(), &env);
    assert_eq!(store.stats().expect("stats").files, 40);
    for i in [0, 39] {
        let file = store
            .file_by_path(&format!("src/f{i:03}.ts"))
            .expect("read")
            .expect("row");
        assert_eq!(
            file.symbols[0].doc_comment.as_deref(),
            Some(format!("/** First old {i}. */").as_str())
        );
    }
    drop(store);
    // The next run (dump-index refreshes first) completes and equals a cold build.
    let after = dump(root.path(), &env);
    let fresh = Temp::new("rebuild-fresh");
    assert_eq!(after, dump(root.path(), &run_env(fresh.path())));
}

#[test]
fn cancelled_cold_build_leaves_no_partial_rows() {
    let root = Temp::new("cold");
    tree(&root, 40, "cold");
    let idx = Temp::new("cold-idx");
    let env = run_env(idx.path());
    let mut store = open_store(root.path(), &env);
    let mut hooks = cancel_at(5);
    let error = indexer::index_project_with(root.path(), &mut store, &mut hooks, &env.index)
        .expect_err("cancelled");
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert_eq!(store.stats().expect("stats").files, 0, "no rows committed");
    // Nothing of the build is recorded either: the extractor versions commit with the rows.
    assert_eq!(
        store.get_meta("symbolExtractorVersion").expect("meta"),
        None
    );
    drop(store);
    assert_eq!(integrity(root.path(), &env), "ok");
    let fresh = Temp::new("cold-fresh");
    assert_eq!(
        dump(root.path(), &env),
        dump(root.path(), &run_env(fresh.path()))
    );
}

#[test]
fn cancelled_incremental_run_keeps_whole_chunks_and_finishes_later() {
    let root = Temp::new("incremental");
    // More than one chunk (`threads * 32`, at least 128 files).
    tree(&root, 300, "old");
    let idx = Temp::new("incremental-idx");
    let env = run_env(idx.path());
    dump(root.path(), &env);
    tree(&root, 300, "new");

    let mut store = open_store(root.path(), &env);
    let mut hooks = cancel_at(140);
    let error = indexer::index_project_with(root.path(), &mut store, &mut hooks, &env.index)
        .expect_err("cancelled");
    assert_eq!(error.code, ErrorCode::Cancelled);
    // Chunks committed before the cancel are kept; the rest still hold the old rows.
    let doc = |i: usize| {
        store
            .file_by_path(&format!("src/f{i:03}.ts"))
            .expect("read")
            .expect("row")
            .symbols[0]
            .doc_comment
            .clone()
    };
    assert_eq!(doc(0).as_deref(), Some("/** First new 0. */"));
    assert_eq!(doc(299).as_deref(), Some("/** First old 299. */"));
    assert_eq!(store.stats().expect("stats").files, 300);
    drop(store);
    assert_eq!(integrity(root.path(), &env), "ok");
    let fresh = Temp::new("incremental-fresh");
    assert_eq!(
        dump(root.path(), &env),
        dump(root.path(), &run_env(fresh.path()))
    );
}

#[test]
fn a_cancelled_token_stops_before_discovery_ends() {
    let root = Temp::new("early");
    tree(&root, 20, "x");
    let idx = Temp::new("early-idx");
    let env = run_env(idx.path());
    let token = WorkToken::new();
    token.cancel();
    let mut hooks = StderrHooks::new(false, Duration::from_secs(5), Vec::new()).with_token(token);
    let mut store = open_store(root.path(), &env);
    let error = indexer::index_project_with(root.path(), &mut store, &mut hooks, &env.index)
        .expect_err("cancelled");
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert_eq!(store.stats().expect("stats").files, 0);
}

#[test]
fn a_bound_store_stops_a_statement_once_cancelled() {
    let root = Temp::new("bound");
    tree(&root, 300, "x");
    let idx = Temp::new("bound-idx");
    let env = run_env(idx.path());
    dump(root.path(), &env);
    let mut store = open_store(root.path(), &env);
    let token = WorkToken::new();
    store.bind(Some(&token)).expect("bind");
    assert!(store.all_files().is_ok());
    token.cancel();
    // The progress callback answers "stop" for a statement of any length.
    let error = store
        .all_candidate_files()
        .expect_err("interrupted statement");
    assert!(matches!(error, ace_store::StoreError::Cancelled), "{error}");
    store.bind(None).expect("unbind");
    assert_eq!(store.all_files().expect("unbound").len(), 300);
}

// ── embed ──────────────────────────────────────────────────────────

/// The fake, cancelling its token when call `at` starts (the call still answers).
struct CancelOnCall {
    inner: FakeEmbedder,
    token: WorkToken,
    at: usize,
    calls: usize,
}

impl Embedder for CancelOnCall {
    fn model(&self) -> &str {
        self.inner.model()
    }
    fn dimension(&self) -> usize {
        Embedder::dimension(&self.inner)
    }
    fn max_chars(&self) -> usize {
        self.inner.max_chars()
    }
    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.calls += 1;
        if self.calls == self.at {
            self.token.cancel();
        }
        self.inner.embed_documents(texts)
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.inner.embed_query(text)
    }
}

fn small_batches() -> EmbedOptions {
    EmbedOptions {
        batch: ace_core::embedding::BatchSize::Fixed(4),
        write_batch: 8,
        sort_by_length: true,
    }
}

fn matrix(root: &Path, env: &RunEnv) -> ace_store::vectors::VectorMatrix {
    open_store(root, env)
        .load_vector_matrix()
        .expect("matrix")
        .expect("model")
}

#[test]
fn cancelled_embed_keeps_committed_batches_and_finishes_later() {
    let root = Temp::new("embed");
    tree(&root, 12, "embed");
    let idx = Temp::new("embed-idx");
    let env = run_env(idx.path());
    dump(root.path(), &env);

    let token = WorkToken::new();
    let mut embedder = CancelOnCall {
        inner: FakeEmbedder::new(16),
        token: token.clone(),
        at: 5,
        calls: 0,
    };
    let mut hooks = StderrHooks::new(true, Duration::from_secs(5), Vec::new()).with_token(token);
    let mut store = open_store(root.path(), &env);
    let error = embed_project_with(
        &mut store,
        &mut embedder,
        false,
        &small_batches(),
        &mut hooks,
    )
    .expect_err("cancelled");
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert_eq!(embedder.calls, 5, "no model call after the cancel");
    // Two write batches of 8 groups committed (calls 1-2 and 3-4); call 5's vectors are dropped.
    let status = store.embedding_status().expect("status");
    assert_eq!(status.embedded, 16);
    assert_eq!(status.total, 36);
    drop(store);
    assert_eq!(integrity(root.path(), &env), "ok");

    // A later embed does the rest; the vectors equal an uninterrupted run's.
    let mut store = open_store(root.path(), &env);
    let report = embed_project_with(
        &mut store,
        &mut FakeEmbedder::new(16),
        false,
        &small_batches(),
        &mut NoHooks,
    )
    .expect("resume");
    assert_eq!(report.outcome.embedded + report.outcome.reused, 20);
    drop(store);
    let fresh_idx = Temp::new("embed-fresh");
    let fresh = run_env(fresh_idx.path());
    dump(root.path(), &fresh);
    let mut store = open_store(root.path(), &fresh);
    embed_project_with(
        &mut store,
        &mut FakeEmbedder::new(16),
        false,
        &small_batches(),
        &mut NoHooks,
    )
    .expect("fresh embed");
    drop(store);
    assert_eq!(matrix(root.path(), &env), matrix(root.path(), &fresh));
}

/// A model call that runs until its bound token is cancelled (a run ONNX Runtime terminates).
struct BlocksUntilTerminated {
    inner: FakeEmbedder,
    token: Option<WorkToken>,
    calls: Arc<AtomicUsize>,
}

impl Embedder for BlocksUntilTerminated {
    fn model(&self) -> &str {
        self.inner.model()
    }
    fn dimension(&self) -> usize {
        Embedder::dimension(&self.inner)
    }
    fn max_chars(&self) -> usize {
        self.inner.max_chars()
    }
    fn embed_documents(&mut self, _texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let token = self
            .token
            .clone()
            .ok_or(EmbedError::Runtime("unbound".into()))?;
        let deadline = Instant::now() + Duration::from_secs(60);
        while !token.is_cancelled() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(EmbedError::Cancelled)
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.inner.embed_query(text)
    }
    fn bind(&mut self, token: Option<&WorkToken>) {
        self.token = token.cloned();
    }
}

#[test]
fn cancelling_terminates_the_model_call_in_progress() {
    let root = Temp::new("terminate");
    tree(&root, 4, "t");
    let idx = Temp::new("terminate-idx");
    let env = run_env(idx.path());
    dump(root.path(), &env);
    let token = WorkToken::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let canceller = {
        let (token, calls) = (token.clone(), calls.clone());
        std::thread::spawn(move || {
            while calls.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(50));
            token.cancel();
            Instant::now()
        })
    };
    let mut embedder = BlocksUntilTerminated {
        inner: FakeEmbedder::new(16),
        token: None,
        calls: calls.clone(),
    };
    let mut hooks =
        StderrHooks::new(true, Duration::from_secs(5), Vec::new()).with_token(token.clone());
    let mut store = open_store(root.path(), &env);
    let error = embed_project_with(
        &mut store,
        &mut embedder,
        false,
        &small_batches(),
        &mut hooks,
    )
    .expect_err("cancelled");
    let cancelled_at = canceller.join().expect("canceller");
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert!(cancelled_at.elapsed() < Duration::from_secs(5));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(embedder.token.is_none(), "unbound after the run");
    assert_eq!(store.embedding_status().expect("status").embedded, 0);
}

// ── the writer lock held by another process ─────────────────────────

const HOLD_INDEX: &str = "ACE_CANCEL_HOLD_INDEX";
const HOLD_MARKER: &str = "ACE_CANCEL_HOLD_MARKER";
const HOLD_RELEASE: &str = "ACE_CANCEL_HOLD_RELEASE";

/// Not a test of its own: the body of the lock-holding child process. Does nothing unless the
/// child variables are set.
#[test]
fn child_hold_writer_lock() {
    let (Ok(index), Ok(marker), Ok(release)) = (
        std::env::var(HOLD_INDEX),
        std::env::var(HOLD_MARKER),
        std::env::var(HOLD_RELEASE),
    ) else {
        return;
    };
    let mut store = Store::open(Path::new(&index)).expect("open");
    store.set_command("ace reindex");
    let lock = store
        .lock_writer(&mut |_: &LockWaitReport| panic!("the child must not wait"))
        .expect("lock");
    std::fs::write(&marker, "held").expect("marker");
    let deadline = Instant::now() + Duration::from_secs(120);
    while !Path::new(&release).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(lock);
}

/// A child process holding the writer lock of `db` until [`Holder::release`].
struct Holder {
    child: std::process::Child,
    release: PathBuf,
}

impl Holder {
    fn start(db: &Path, scratch: &Path) -> Holder {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let marker = scratch.join(format!("held-{id}"));
        let release = scratch.join(format!("release-{id}"));
        let mut child = std::process::Command::new(std::env::current_exe().expect("test exe"))
            .args([
                "child_hold_writer_lock",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HOLD_INDEX, db)
            .env(HOLD_MARKER, &marker)
            .env(HOLD_RELEASE, &release)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn child");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !marker.exists() {
            assert!(Instant::now() < deadline, "the child never took the lock");
            if let Some(status) = child.try_wait().expect("try_wait") {
                panic!("child exited early: {status}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Holder { child, release }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn release(mut self) {
        std::fs::write(&self.release, "go").expect("release");
        let _ = self.child.wait();
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.release, "go");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A stderr that the test reads while the command still runs.
#[derive(Clone, Default)]
struct SharedOut(Arc<Mutex<Vec<u8>>>);

impl Write for SharedOut {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SharedOut {
    fn text(&self) -> String {
        String::from_utf8_lossy(
            &self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_owned()
    }

    fn wait_for(&self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !self.text().contains(needle) {
            assert!(
                Instant::now() < deadline,
                "no {needle:?} in {:?}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// An index of `root` with one file edited since, so the next run needs the writer lock.
fn edited_index(label: &str) -> (Temp, Temp, RunEnv) {
    let root = Temp::new(label);
    tree(&root, 6, "a");
    let idx = Temp::new(&format!("{label}-idx"));
    let env = run_env(idx.path());
    dump(root.path(), &env);
    root.write("src/f000.ts", "export function edited() { return 1; }\n");
    (root, idx, env)
}

type Waiter = std::thread::JoinHandle<Result<indexer::IndexSummary, ace_core::envelope::CliError>>;

fn start_waiter(root: &Path, env: &RunEnv, out: &SharedOut, token: &WorkToken) -> Waiter {
    let (root, env, out, token) = (root.to_path_buf(), env.clone(), out.clone(), token.clone());
    std::thread::spawn(move || {
        let mut store = open_store(&root, &env);
        let mut hooks = StderrHooks::new(false, Duration::from_secs(60), out).with_token(token);
        indexer::index_project_with(&root, &mut store, &mut hooks, &env.index)
    })
}

#[test]
fn a_writer_waits_visibly_for_another_process_then_proceeds() {
    let (root, idx, env) = edited_index("wait");
    let holder = Holder::start(&db_path(root.path(), &env), idx.path());
    let out = SharedOut::default();
    let waiter = start_waiter(root.path(), &env, &out, &WorkToken::new());
    out.wait_for(&format!(
        "[ace] another ace process (pid {}, ace reindex) is updating this index; waiting for it to finish\n",
        holder.pid()
    ));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !waiter.is_finished(),
        "still waiting while the lock is held"
    );
    holder.release();
    let summary = waiter.join().expect("thread").expect("index");
    assert_eq!(summary.indexed, 1);
    // One line: the wait was shorter than the 5 s report interval.
    assert_eq!(out.text().lines().count(), 1, "{}", out.text());
    assert!(
        open_store(root.path(), &env)
            .search_candidates("edited", &["edited".to_string()])
            .expect("search")
            .iter()
            .any(|file| file.relative_path == "src/f000.ts")
    );
}

#[test]
fn a_waiting_writer_stops_promptly_when_cancelled() {
    let (root, idx, env) = edited_index("wait-cancel");
    let holder = Holder::start(&db_path(root.path(), &env), idx.path());
    let out = SharedOut::default();
    let token = WorkToken::new();
    let waiter = start_waiter(root.path(), &env, &out, &token);
    out.wait_for("waiting for it to finish");
    let ticks = token.ticks();
    std::thread::sleep(Duration::from_millis(200));
    assert!(token.ticks() > ticks, "each step of the wait ticks");
    let cancelled = Instant::now();
    token.cancel();
    let error = waiter.join().expect("thread").expect_err("cancelled");
    assert_eq!(error.code, ErrorCode::Cancelled);
    assert!(
        cancelled.elapsed() < Duration::from_secs(1),
        "stopped within a step or two: {:?}",
        cancelled.elapsed()
    );
    // The holder's work is untouched and the index still opens.
    holder.release();
    assert_eq!(integrity(root.path(), &env), "ok");
}
