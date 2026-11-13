//! `ace embed` and hybrid / embed-only `query` through the engine (contract `embeddings.md`
//! sections 6-8): `embed_project` counts, progress and locking, the translated
//! `tests/query-dense.test.mjs` cases, the query gate (with deviation `E-D1`) and the `StderrHooks`
//! embed throttle. Only the fake embedder runs.

use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{CliError, ErrorCode, QueryMatch, QueryMode};
use ace_core::relevance::build_query_terms;
use ace_core::request::{Command, EmbedRequest, GlobalOptions, QueryTextRequest, Request};
use ace_embed::fake::FakeEmbedder;
use ace_embed::{DefaultLoader, EmbedError, Embedder, EmbedderLoader, LoadRequest};
use ace_engine::commands::{self, RunEnv};
use ace_engine::embed::{EmbedOutcome, EmbedSettings, embed_project};
use ace_engine::indexer::{IndexHooks, IndexOptions, StderrHooks, index_project_with};
use ace_engine::location::Env;
use ace_engine::query::{QueryOptions, run_query, seed_candidates};
use ace_store::Store;
use ace_store::vectors::{DenseHit, nearest};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const DIM: usize = 16;
static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new(label: &str) -> Temp {
        let path = ace_engine::platform::canonicalize(&std::env::temp_dir())
            .expect("canonical temp dir")
            .join(format!(
                "m3c-{label}-{}-{}",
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
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        // A later mtime, so an incremental index sees the change.
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        file.set_modified(later).unwrap();
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Records what a command reports through its hooks.
#[derive(Default)]
struct Recorder {
    progress: Vec<(usize, usize)>,
    notices: Vec<String>,
    waits: usize,
}

impl IndexHooks for Recorder {
    fn progress(&mut self, _done: usize, _total: usize) {}
    fn writer_wait(&mut self) {
        self.waits += 1;
    }
    fn trace(&mut self, _line: &str) {}
    fn notice(&mut self, line: &str) {
        self.notices.push(line.to_string());
    }
    fn embed_progress(&mut self, done: usize, total: usize) {
        self.progress.push((done, total));
    }
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn options() -> IndexOptions {
    IndexOptions {
        threads: 2,
        trace: false,
    }
}

/// A root with the q1 fixture of `examples/query/lexical-q1.json` (the embeddings examples' root).
fn q1_root() -> Temp {
    let root = Temp::new("q1");
    let text = std::fs::read_to_string(
        repo().join("plans/rust-port/contracts/examples/query/lexical-q1.json"),
    )
    .expect("q1 fixture");
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    for (path, content) in parsed["fixture"].as_object().unwrap() {
        root.write(path, content.as_str().unwrap());
    }
    root
}

/// A root with `tests/fixtures/cpp-project` plus `extra` files (`copyCppFixture`).
fn cpp_root(extra: &[(&str, &str)]) -> Temp {
    let root = Temp::new("cpp");
    let fixture = repo().join("tests/fixtures/cpp-project");
    for entry in std::fs::read_dir(&fixture).unwrap() {
        let entry = entry.unwrap();
        let content = std::fs::read_to_string(entry.path()).unwrap();
        root.write(entry.file_name().to_str().unwrap(), &content);
    }
    for (name, content) in extra {
        root.write(name, content);
    }
    root
}

fn open_indexed(root: &Path, db: &Path) -> Store {
    let mut store = Store::open(db).expect("open store");
    index_project_with(root, &mut store, &mut Recorder::default(), &options()).expect("index");
    store
}

fn embed(store: &mut Store, force: bool) -> (EmbedOutcome, Recorder) {
    let mut hooks = Recorder::default();
    let mut fake = FakeEmbedder::new(DIM);
    let outcome = embed_project(store, &mut fake, force, &mut hooks).expect("embed");
    (outcome, hooks)
}

fn outcome(embedded: u64, reused: u64, total: u64) -> EmbedOutcome {
    EmbedOutcome {
        embedded,
        reused,
        total,
    }
}

// ── embed_project ───────────────────────────────────────────────

#[test]
fn embed_project_reproduces_the_recorded_counts_and_progress() {
    let root = q1_root();
    let db = Temp::new("q1-db");
    let mut store = open_indexed(root.path(), &db.path().join("index.db"));

    // E01: every symbol, progress after phase 1 and after each batch of 32 groups.
    let (first, hooks) = embed(&mut store, false);
    assert_eq!(first, outcome(39, 0, 39));
    assert_eq!(hooks.progress, [(0, 39), (32, 39), (39, 39)]);
    let status = store.embedding_status().unwrap();
    assert_eq!(
        (
            status.model.as_deref(),
            status.dim,
            status.embedded,
            status.total
        ),
        (Some("fake"), Some(16), 39, 39)
    );

    // E02: nothing pending still reports `0/0`.
    let (again, hooks) = embed(&mut store, false);
    assert_eq!(again, outcome(0, 0, 0));
    assert_eq!(hooks.progress, [(0, 0)]);

    // E05: one symbol added; the file's unchanged symbols were relinked while indexing.
    root.write(
        "lib/data.ts",
        "export function getUsers() { return []; }\nfunction loadAccounts() { return []; }\nexport function saveAccounts() {}\n",
    );
    index_project_with(
        root.path(),
        &mut store,
        &mut Recorder::default(),
        &options(),
    )
    .unwrap();
    let (edited, hooks) = embed(&mut store, false);
    assert_eq!(edited, outcome(1, 0, 1));
    assert_eq!(hooks.progress, [(0, 1), (1, 1)]);

    // E06: `--force` embeds everything again.
    let (forced, _) = embed(&mut store, true);
    assert_eq!(forced, outcome(40, 0, 40));
    assert_eq!(store.embedding_status().unwrap().embedded, 40);
}

#[test]
fn a_removed_and_restored_symbol_relinks_from_the_cache() {
    let root = Temp::new("dup");
    root.write("a.ts", "export function alpha() {}\n");
    let db = Temp::new("dup-db");
    let mut store = open_indexed(root.path(), &db.path().join("index.db"));
    assert_eq!(embed(&mut store, false).0, outcome(1, 0, 1));
    // A second root's store has nothing cached; deleting and re-adding the file relinks it at
    // index time, so nothing is pending.
    std::fs::remove_file(root.path().join("a.ts")).unwrap();
    index_project_with(
        root.path(),
        &mut store,
        &mut Recorder::default(),
        &options(),
    )
    .unwrap();
    root.write("a.ts", "export function alpha() {}\n");
    index_project_with(
        root.path(),
        &mut store,
        &mut Recorder::default(),
        &options(),
    )
    .unwrap();
    let status = store.embedding_status().unwrap();
    assert_eq!((status.embedded, status.total), (1, 1));
    assert_eq!(embed(&mut store, false).0, outcome(0, 0, 0));
}

/// Deviation `X4-body` changes what the index stores, so switching it rebuilds the index; the
/// vectors of unchanged symbols are relinked from the cache and nothing needs embedding again.
#[test]
fn vectors_survive_the_rebuild_that_adds_body_text() {
    let root = Temp::new("body-vectors");
    root.write("a.ts", "export function alpha() {\n  return pelican;\n}\n");
    let db = Temp::new("body-vectors-db");
    let path = db.path().join("index.db");
    let mut store = Store::open(&path).expect("open store");
    deviation::scoped(deviation::ALL, || {
        index_project_with(
            root.path(),
            &mut store,
            &mut Recorder::default(),
            &options(),
        )
        .expect("oracle index");
    });
    assert!(store.body_matches("\"pelican\"", 10).unwrap().is_empty());
    assert_eq!(embed(&mut store, false).0, outcome(1, 0, 1));
    deviation::scoped(deviation::NONE, || {
        index_project_with(
            root.path(),
            &mut store,
            &mut Recorder::default(),
            &options(),
        )
        .expect("index with body text");
    });
    assert_eq!(store.body_matches("\"pelican\"", 10).unwrap().len(), 1);
    let status = store.embedding_status().unwrap();
    assert_eq!((status.embedded, status.total), (1, 1));
    assert_eq!(embed(&mut store, false).0, outcome(0, 0, 0));
}

/// Counts model calls; the first call has another store take the writer lock and hold it for a
/// while, which only works when `embed_project` does not hold the lock across the model call.
struct LockingSpy {
    inner: FakeEmbedder,
    db: PathBuf,
    calls: usize,
    holder: Option<std::thread::JoinHandle<()>>,
}

impl Embedder for LockingSpy {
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
        if self.calls == 1 {
            let (locked, wait) = std::sync::mpsc::channel();
            let db = self.db.clone();
            self.holder = Some(std::thread::spawn(move || {
                let other = Store::open(&db).expect("second store");
                let lock = other
                    .lock_writer(&mut || panic!("the lock is held across the model call"))
                    .expect("lock");
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                drop(lock);
            }));
            wait.recv_timeout(Duration::from_secs(20))
                .expect("the second store took the lock");
        }
        self.inner.embed_documents(texts)
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.inner.embed_query(text)
    }
}

#[test]
fn embed_takes_the_writer_lock_per_transaction_only() {
    let root = q1_root();
    let db = Temp::new("lock-db");
    let db_path = db.path().join("index.db");
    let mut store = open_indexed(root.path(), &db_path);
    let mut spy = LockingSpy {
        inner: FakeEmbedder::new(DIM),
        db: db_path,
        calls: 0,
        holder: None,
    };
    let mut hooks = Recorder::default();
    let result = embed_project(&mut store, &mut spy, false, &mut hooks).expect("embed");
    spy.holder.take().unwrap().join().unwrap();
    assert_eq!(result, outcome(39, 0, 39));
    assert_eq!(spy.calls, 2);
    // The batch written after the first model call waited for the other writer.
    assert_eq!(hooks.waits, 1);
    assert_eq!(hooks.progress, [(0, 39), (32, 39), (39, 39)]);
}

#[test]
fn stderr_hooks_throttle_embed_progress() {
    let lines = |quiet: bool, interval: Duration| {
        let mut hooks = StderrHooks::new(quiet, Duration::from_secs(5), Vec::new())
            .with_embed_interval(interval);
        for (done, total) in [(0, 40), (32, 40), (40, 40)] {
            hooks.embed_progress(done, total);
        }
        String::from_utf8(hooks.into_inner()).unwrap()
    };
    // E01 (interval 0): every line; E06b (default 2000 ms): the first and the last.
    assert_eq!(
        lines(false, Duration::ZERO),
        "Embedding 0/40\u{2026}\nEmbedding 32/40\u{2026}\nEmbedding 40/40\u{2026}\n"
    );
    assert_eq!(
        lines(false, Duration::from_millis(2000)),
        "Embedding 0/40\u{2026}\nEmbedding 40/40\u{2026}\n"
    );
    assert_eq!(lines(true, Duration::ZERO), "");
    // Indexing progress keeps its own clock: a fresh hook prints nothing within 5 s.
    let mut hooks = StderrHooks::new(false, Duration::from_secs(5), Vec::new());
    hooks.progress(0, 1);
    hooks.embed_progress(0, 0);
    assert_eq!(
        String::from_utf8(hooks.into_inner()).unwrap(),
        "Embedding 0/0\u{2026}\n"
    );
}

// ── query-dense.test.mjs ────────────────────────────────────────

struct Project {
    _root: Temp,
    _db: Temp,
    store: Store,
}

fn make_project(extra: &[(&str, &str)]) -> Project {
    let root = cpp_root(extra);
    let db = Temp::new("dense-db");
    let mut store = open_indexed(root.path(), &db.path().join("index.db"));
    embed(&mut store, false);
    Project {
        _root: root,
        _db: db,
        store,
    }
}

fn dense_for(store: &Store, query: &str) -> Vec<DenseHit> {
    let vector = FakeEmbedder::new(DIM).embed_query(query).unwrap();
    let matrix = store.load_vector_matrix().unwrap().expect("vectors");
    nearest(&matrix, &vector, 50)
}

#[derive(Clone, Copy)]
struct Opts {
    max: usize,
    mode: QueryMode,
    symbols_only: bool,
    files_only: bool,
    cutoff: bool,
}

const fn opts(mode: QueryMode) -> Opts {
    Opts {
        max: 5,
        mode,
        symbols_only: false,
        files_only: false,
        cutoff: false,
    }
}

fn run(
    store: &Store,
    query: &str,
    dense: &[DenseHit],
    seeds: &[DenseHit],
    o: Opts,
) -> Vec<QueryMatch> {
    let candidates = seed_candidates(store, &build_query_terms(query), 5, seeds).unwrap();
    run_query(
        &candidates,
        &QueryOptions {
            query,
            from: None,
            max: o.max,
            exact: false,
            kinds: &[],
            symbols_only: o.symbols_only,
            files_only: o.files_only,
            apply_score_cutoff: o.cutoff,
            mode: o.mode,
            dense,
        },
    )
}

fn query(store: &Store, q: &str, o: Opts) -> Vec<QueryMatch> {
    let dense = dense_for(store, q);
    run(store, q, &dense, &dense, o)
}

fn assert_non_increasing(results: &[QueryMatch]) {
    for pair in results.windows(2) {
        assert!(
            pair[0].score >= pair[1].score,
            "scores must be non-increasing"
        );
    }
}

fn rrf(rank: Option<u32>, weight: f64) -> f64 {
    rank.map_or(0.0, |rank| (1000.0 * weight) / (60.0 + f64::from(rank)))
}

const OVERLOADS: &str = "#pragma once\n/// Frobnicate an integer quantity\nint f(int);\n/// Frobnicate a real quantity\nint f(double);\n";
const DOCUMENTED: &str = "#pragma once\n/// zebra quokka wombat platypus\nint gearboxThing(int);\n";

#[test]
fn hybrid_surfaces_a_symbol_with_zero_lexical_overlap_via_its_dense_rank() {
    // Oracle extraction: under deviation `X3-doc` the doc comment after `#pragma once` is kept, so
    // the symbol would also match lexically.
    deviation::scoped(deviation::ALL, zero_lexical_overlap);
}

fn zero_lexical_overlap() {
    let project = make_project(&[("documented.h", DOCUMENTED)]);
    let q = "zebra quokka wombat platypus";
    assert!(!dense_for(&project.store, q).is_empty());
    let results = query(&project.store, q, opts(QueryMode::Hybrid));
    let hit = results
        .iter()
        .find(|r| r.symbol.as_deref() == Some("gearboxThing"))
        .expect("gearboxThing");
    assert!(hit.dense_rank.is_some_and(|rank| rank >= 1));
    assert_eq!(hit.lexical_score, None);
    assert_eq!(hit.lexical_rank, None);
    assert_eq!(hit.primary_reason, "dense");
    assert!(hit.reasons.contains(&"dense"));
    assert_eq!(hit.matched_on, ["dense"]);
    assert!(hit.dense_similarity.is_some());
    assert_eq!(hit.kind.map(|k| k.as_str()), Some("function"));
    assert!(hit.line.is_some());
    assert!(hit.signature.as_deref().unwrap().contains("gearboxThing"));
    assert_eq!(
        hit.suggested_command,
        "ace inspect documented.h --symbol gearboxThing"
    );
    assert!(hit.score > 0.0);
}

#[test]
fn lexical_mode_ignores_dense_hits() {
    let project = make_project(&[("overloads.h", OVERLOADS)]);
    let q = "widget draw";
    let dense = dense_for(&project.store, q);
    let with_dense = run(&project.store, q, &dense, &[], opts(QueryMode::Lexical));
    let without = run(&project.store, q, &[], &[], opts(QueryMode::Lexical));
    assert!(!with_dense.is_empty());
    assert_eq!(with_dense, without);
    for r in &with_dense {
        assert_eq!((r.dense_rank, r.lexical_rank), (None, None));
        if r.symbol.is_some() {
            assert_eq!(r.lexical_score, Some(r.score));
        }
    }
}

#[test]
fn dense_mode_returns_only_dense_ranked_symbols_scored_by_similarity() {
    let project = make_project(&[("overloads.h", OVERLOADS)]);
    let q = "frobnicate quantity";
    let dense = dense_for(&project.store, q);
    let o = Opts {
        max: 50,
        symbols_only: true,
        ..opts(QueryMode::Dense)
    };
    let results = query(&project.store, q, o);
    assert!(!results.is_empty());
    for r in &results {
        assert!(r.symbol.is_some());
        assert!(r.dense_rank.is_some());
        assert_eq!((r.lexical_score, r.lexical_rank), (None, None));
        assert!((r.score - r.dense_similarity.unwrap() * 1000.0).abs() < 1e-9);
    }
    assert_non_increasing(&results);

    let few = &dense[..2];
    let limited = run(&project.store, q, few, few, o);
    assert!(limited.len() <= 2);
    for r in &limited {
        assert!(few.iter().any(|d| Some(d.rank) == r.dense_rank));
    }
}

#[test]
fn hybrid_score_in_both_lists_beats_a_single_list_at_equal_ranks() {
    let project = make_project(&[("overloads.h", OVERLOADS)]);
    let o = Opts {
        max: 50,
        symbols_only: true,
        ..opts(QueryMode::Hybrid)
    };
    let results = query(&project.store, "draw renderer", o);
    let both: Vec<_> = results
        .iter()
        .filter(|r| r.lexical_rank.is_some() && r.dense_rank.is_some())
        .collect();
    assert!(!both.is_empty(), "expected a symbol in both lists");
    for r in &results {
        let expected = rrf(r.lexical_rank, 1.0) + rrf(r.dense_rank, 0.7);
        assert!((r.score - expected).abs() < 1e-9);
    }
    for b in &both {
        for r in &results {
            if r.lexical_rank == b.lexical_rank && r.dense_rank.is_none() {
                assert!(b.score > r.score);
            }
            if r.dense_rank == b.dense_rank && r.lexical_rank.is_none() {
                assert!(b.score > r.score);
            }
        }
        assert!(b.score > rrf(b.lexical_rank, 1.0));
        assert!(b.score > rrf(b.dense_rank, 0.7));
    }
    assert_non_increasing(&results);
}

#[test]
fn same_named_overloads_get_distinct_dense_ranks() {
    let project = make_project(&[("overloads.h", OVERLOADS)]);
    let q = "frobnicate quantity";
    for mode in [QueryMode::Dense, QueryMode::Hybrid] {
        let o = Opts {
            max: 50,
            symbols_only: true,
            ..opts(mode)
        };
        let results = query(&project.store, q, o);
        let overloads: Vec<_> = results
            .iter()
            .filter(|r| r.file == "overloads.h" && r.symbol.as_deref() == Some("f"))
            .collect();
        assert_eq!(overloads.len(), 2, "the per-file cap lets both through");
        assert_ne!(overloads[0].dense_rank, overloads[1].dense_rank);
        if mode == QueryMode::Dense {
            assert_ne!(overloads[0].line, overloads[1].line);
            for r in &overloads {
                let signature = r.signature.as_deref().unwrap();
                assert!(
                    signature == "int f(int)"
                        || signature == "int f(double)"
                        || signature.starts_with("int f(")
                );
            }
        }
    }
}

#[test]
fn score_drop_cutoff_applies_to_fused_scores() {
    let project = make_project(&[("overloads.h", OVERLOADS)]);
    let q = "widget draw";
    let cut = query(
        &project.store,
        q,
        Opts {
            max: 4,
            cutoff: true,
            ..opts(QueryMode::Hybrid)
        },
    );
    let uncut = query(
        &project.store,
        q,
        Opts {
            max: 4,
            ..opts(QueryMode::Hybrid)
        },
    );
    assert!(!cut.is_empty() && cut.len() <= 4);
    assert!(cut.len() <= uncut.len());
    assert_non_increasing(&cut);
    assert_eq!(cut[..], uncut[..cut.len()]);
    for i in 3..cut.len() {
        assert!(cut[i].score >= cut[i - 1].score * 0.7);
        assert!(cut[i].score >= cut[0].score * 0.5);
    }
    if cut.len() < uncut.len() && cut.len() >= 3 {
        let next = &uncut[cut.len()];
        let previous = &cut[cut.len() - 1];
        assert!(next.score < previous.score * 0.7 || next.score < cut[0].score * 0.5);
    }
}

#[test]
fn hybrid_file_matches_carry_lexical_score_and_a_fused_score() {
    let project = make_project(&[("overloads.h", OVERLOADS), ("documented.h", DOCUMENTED)]);
    let q = "widget";
    let dense = dense_for(&project.store, q);
    let files_only = |mode| Opts {
        max: 50,
        files_only: true,
        ..opts(mode)
    };
    let scored = |results: Vec<QueryMatch>| -> Vec<QueryMatch> {
        results
            .into_iter()
            .filter(|r| !r.reasons.contains(&"symbol-derived"))
            .collect()
    };
    let lexical = scored(run(
        &project.store,
        q,
        &[],
        &dense,
        files_only(QueryMode::Lexical),
    ));
    let hybrid = scored(run(
        &project.store,
        q,
        &dense,
        &dense,
        files_only(QueryMode::Hybrid),
    ));
    assert!(!hybrid.is_empty());
    assert_eq!(hybrid.len(), lexical.len());
    for r in &hybrid {
        let original = lexical.iter().find(|l| l.file == r.file).unwrap().score;
        assert_eq!(r.lexical_score, Some(original));
        let rank = r.lexical_rank.expect("lexical rank");
        assert!(rank >= 1);
        assert!((r.score - (1000.0 * 0.8) / (60.0 + f64::from(rank))).abs() < 1e-9);
    }
    assert_non_increasing(&hybrid);

    let all = run(
        &project.store,
        q,
        &dense,
        &dense,
        Opts {
            max: 50,
            ..opts(QueryMode::Hybrid)
        },
    );
    assert!(all.iter().any(|r| r.symbol.is_some()));
    let nonsense = "zebra quokka wombat platypus";
    let dense = dense_for(&project.store, nonsense);
    let collapsed: Vec<_> = run(
        &project.store,
        nonsense,
        &dense,
        &dense,
        files_only(QueryMode::Hybrid),
    )
    .into_iter()
    .filter(|r| r.reasons.contains(&"symbol-derived"))
    .collect();
    for r in &collapsed {
        let rank = r.dense_rank.expect("dense rank");
        assert!((r.score - ((1000.0 * 0.7) / (60.0 + f64::from(rank)) - 0.01)).abs() < 1e-9);
    }
}

// ── the query gate and `cmd_embed` through `run_with` ───────────

/// The default loader, counting calls and remembering the last request.
#[derive(Default)]
struct CountingLoader {
    calls: Cell<usize>,
    downloads: RefCell<Vec<bool>>,
    fail: Option<EmbedError>,
}

impl EmbedderLoader for CountingLoader {
    fn load(&self, request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
        self.calls.set(self.calls.get() + 1);
        self.downloads.borrow_mut().push(request.allow_download);
        match &self.fail {
            Some(error) => Err(error.clone()),
            None => DefaultLoader.load(request),
        }
    }
}

fn run_env(index_dir: &Path, fake: bool, cache: &Path) -> RunEnv {
    RunEnv {
        env: Env {
            ace_index_dir: Some(index_dir.to_string_lossy().into_owned()),
            ..Env::default()
        },
        index: options(),
        embed: EmbedSettings {
            fake,
            env_model: None,
            cache_dir: cache.to_path_buf(),
            threads: None,
            ..EmbedSettings::default()
        },
    }
}

fn request(root: &Path, command: Command) -> Request {
    Request {
        global: GlobalOptions {
            json: true,
            quiet: false,
            root: Some(root.to_string_lossy().into_owned()),
        },
        command,
    }
}

fn query_request(root: &Path, text: &str, embed_only: bool) -> Request {
    request(
        root,
        Command::Query(QueryTextRequest {
            query: Some(text.into()),
            embed_only,
            ..QueryTextRequest::default()
        }),
    )
}

fn embed_request(root: &Path) -> Request {
    request(root, Command::Embed(EmbedRequest::default()))
}

fn mode_of(result: &Result<ace_core::envelope::Envelope, CliError>) -> String {
    result.as_ref().expect("query").data["mode"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn embed_then_query_through_the_commands() {
    let root = q1_root();
    let idx = Temp::new("cmd-idx");
    let cache = Temp::new("cmd-cache");
    let env = run_env(idx.path(), true, cache.path());
    let loader = CountingLoader::default();

    let mut hooks = Recorder::default();
    let embedded = commands::run_with(
        &embed_request(root.path()),
        root.path(),
        &env,
        &loader,
        &mut hooks,
    )
    .expect("embed");
    let data = &embedded.data;
    assert_eq!(
        (
            data["model"].as_str(),
            data["dim"].as_u64(),
            data["embedded"].as_u64(),
            data["reused"].as_u64(),
            data["total"].as_u64()
        ),
        (Some("fake"), Some(16), Some(39), Some(0), Some(39))
    );
    assert_eq!(embedded.stats["indexedSymbols"], 39);
    assert_eq!(
        (loader.calls.get(), loader.downloads.borrow().clone()),
        (1, vec![true])
    );

    // H02: hybrid, nothing on stderr (H20), the query loaded once without downloads.
    let mut hooks = Recorder::default();
    let result = commands::run_with(
        &query_request(root.path(), "capture", false),
        root.path(),
        &env,
        &loader,
        &mut hooks,
    );
    assert_eq!(mode_of(&result), "hybrid");
    assert!(hooks.notices.is_empty());
    let first = &result.unwrap().data["results"][0];
    assert_eq!(first["symbol"], "start");
    assert_eq!(first["score"].as_f64(), Some(27.348425709081447));
    assert_eq!(*loader.downloads.borrow(), [true, false]);

    // D02: embed-only.
    let result = commands::run_with(
        &query_request(root.path(), "capture", true),
        root.path(),
        &env,
        &loader,
        &mut Recorder::default(),
    );
    assert_eq!(mode_of(&result), "dense");
    assert_eq!(
        result.unwrap().data["results"][0]["score"].as_f64(),
        Some(299.9112260633847)
    );

    // `stats.vectors` from the store (E03).
    let stats = commands::run_with(
        &request(root.path(), Command::Stats),
        root.path(),
        &env,
        &loader,
        &mut Recorder::default(),
    )
    .expect("stats");
    assert_eq!(
        stats.data["vectors"],
        serde_json::json!({"model": "fake", "dtype": "q8", "dim": 16, "embedded": 39, "total": 39})
    );
}

#[test]
fn an_unknown_stored_model_is_internal_for_the_oracle_and_unavailable_under_e_d1() {
    let root = q1_root();
    let idx = Temp::new("d1-idx");
    let cache = Temp::new("d1-cache");
    let fake_env = run_env(idx.path(), true, cache.path());
    commands::run_with(
        &embed_request(root.path()),
        root.path(),
        &fake_env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("embed");
    let env = run_env(idx.path(), false, cache.path());
    let supported = "Unknown embedding model \"fake\". Supported: Snowflake/snowflake-arctic-embed-xs, BAAI/bge-small-en-v1.5, nomic-ai/nomic-embed-text-v1.5, jinaai/jina-embeddings-v2-base-code";

    // M01, M02 (oracle).
    deviation::scoped(deviation::ALL, || {
        for embed_only in [false, true] {
            let error = commands::run_with(
                &query_request(root.path(), "capture", embed_only),
                root.path(),
                &env,
                &DefaultLoader,
                &mut Recorder::default(),
            )
            .expect_err("internal");
            assert_eq!(
                (error.code, error.message.as_str()),
                (ErrorCode::Internal, supported)
            );
        }
    });

    // `E-D1`: notice and lexical results, or `embed_unavailable` under `--embed-only`.
    let only = deviation::ALL & !Deviation::ED1.bit();
    let ((), fires) = deviation::capture(|| {
        deviation::scoped(only, || {
            let mut hooks = Recorder::default();
            let result = commands::run_with(
                &query_request(root.path(), "capture", false),
                root.path(),
                &env,
                &DefaultLoader,
                &mut hooks,
            );
            assert_eq!(mode_of(&result), "lexical");
            assert_eq!(
                hooks.notices,
                ["ace: embedding model unavailable, using lexical search (run \"ace embed\")"]
            );
            let error = commands::run_with(
                &query_request(root.path(), "capture", true),
                root.path(),
                &env,
                &DefaultLoader,
                &mut Recorder::default(),
            )
            .expect_err("unavailable");
            assert_eq!(error.code, ErrorCode::EmbedUnavailable);
            assert!(
                error
                    .message
                    .starts_with("embed_model_unavailable: fake could not be loaded")
            );
            assert!(error.message.ends_with(supported));
        })
    });
    assert_eq!(fires, [(Deviation::ED1, "-".to_string())]);
}

#[test]
fn an_unavailable_model_falls_back_to_lexical_or_fails_under_embed_only() {
    let root = q1_root();
    let idx = Temp::new("r-idx");
    let cache = Temp::new("r-cache");
    let fake_env = run_env(idx.path(), true, cache.path());
    commands::run_with(
        &embed_request(root.path()),
        root.path(),
        &fake_env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("embed");
    let unavailable = CountingLoader {
        fail: Some(EmbedError::Unavailable {
            model: "fake".into(),
            allow_download: false,
            detail: "model file not found: /x".into(),
        }),
        ..CountingLoader::default()
    };
    // R01: notice, lexical.
    let mut hooks = Recorder::default();
    let result = commands::run_with(
        &query_request(root.path(), "capture", false),
        root.path(),
        &fake_env,
        &unavailable,
        &mut hooks,
    );
    assert_eq!(mode_of(&result), "lexical");
    assert_eq!(hooks.notices.len(), 1);
    // R03: exit 5 with the hint naming the cache directory.
    let error = commands::run_with(
        &query_request(root.path(), "capture", true),
        root.path(),
        &fake_env,
        &unavailable,
        &mut Recorder::default(),
    )
    .expect_err("unavailable");
    assert_eq!(error.code, ErrorCode::EmbedUnavailable);
    assert_eq!(
        error.message,
        format!(
            "embed_model_unavailable: fake could not be loaded (run with downloads enabled to fetch it): model file not found: /x\nHint: the model is downloaded from huggingface.co on first use and cached in {} (override with ACE_MODEL_CACHE). Check network access, or copy a populated cache directory to an offline machine.",
            cache.path().display()
        )
    );
    // `--no-embed` and `--exact` never load.
    let calls = unavailable.calls.get();
    let lexical = request(
        root.path(),
        Command::Query(QueryTextRequest {
            query: Some("capture".into()),
            no_embed: true,
            ..QueryTextRequest::default()
        }),
    );
    let result = commands::run_with(
        &lexical,
        root.path(),
        &fake_env,
        &unavailable,
        &mut Recorder::default(),
    );
    assert_eq!(mode_of(&result), "lexical");
    assert_eq!(unavailable.calls.get(), calls);
}

#[test]
fn half_embedded_is_hybrid_and_less_is_lexical_with_a_notice() {
    let root = Temp::new("half");
    root.write(
        "a.ts",
        "export function alpha() {}\nexport function beta() {}\n",
    );
    let idx = Temp::new("half-idx");
    let cache = Temp::new("half-cache");
    let env = run_env(idx.path(), true, cache.path());
    commands::run_with(
        &embed_request(root.path()),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("embed");
    // 2 of 4 embedded: still hybrid (inclusive threshold).
    root.write(
        "b.ts",
        "export function gamma() {}\nexport function delta() {}\n",
    );
    let result = commands::run_with(
        &query_request(root.path(), "alpha", false),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    );
    assert_eq!(mode_of(&result), "hybrid");
    // 2 of 5: lexical, the "run ace embed" notice, and the `--embed-only` failure text (P02, P03).
    root.write("c.ts", "export function epsilon() {}\n");
    let mut hooks = Recorder::default();
    let result = commands::run_with(
        &query_request(root.path(), "alpha", false),
        root.path(),
        &env,
        &DefaultLoader,
        &mut hooks,
    );
    assert_eq!(mode_of(&result), "lexical");
    assert_eq!(
        hooks.notices,
        ["ace: run \"ace embed\" to enable semantic results"]
    );
    let error = commands::run_with(
        &query_request(root.path(), "alpha", true),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect_err("partial");
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            ErrorCode::EmbedUnavailable,
            "Only 2/5 symbols are embedded. Run \"ace embed\" to finish."
        )
    );
}

// ── batching, options and `ace benchmark` ───────────────────────

fn embed_with(
    settings: impl FnOnce(&mut EmbedSettings),
    command: EmbedRequest,
) -> serde_json::Value {
    let root = q1_root();
    let idx = Temp::new("opt-idx");
    let cache = Temp::new("opt-cache");
    let mut env = run_env(idx.path(), true, cache.path());
    settings(&mut env.embed);
    commands::run_with(
        &request(root.path(), Command::Embed(command)),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("embed")
    .data
}

#[test]
fn batch_options_do_not_change_what_is_stored() {
    let sizes = |batch: &str, write: &str| {
        let root = q1_root();
        let idx = Temp::new("b-idx");
        let mut store = open_indexed(root.path(), &idx.path().join("a.db"));
        let mut fake = FakeEmbedder::new(DIM);
        let options = ace_engine::embed::EmbedOptions {
            batch: ace_core::embedding::parse_batch_size(batch, "b").unwrap(),
            write_batch: write.parse().unwrap(),
            sort_by_length: true,
        };
        let mut hooks = Recorder::default();
        let report = ace_engine::embed::embed_project_with(
            &mut store, &mut fake, false, &options, &mut hooks,
        )
        .expect("embed");
        let status = store.embedding_status().unwrap();
        (
            report.outcome.embedded,
            status.embedded,
            report.batch_size,
            report.trials.len(),
        )
    };
    let one = sizes("1", "4096");
    let many = sizes("7", "3");
    assert_eq!((one.0, one.1), (many.0, many.1));
    assert_eq!((one.2, many.2), (1, 7));
    // `auto` times the candidate sizes that fit the sample and picks one of them.
    let auto = sizes("auto", "4096");
    assert_eq!(auto.0, one.0);
    assert!(auto.3 >= 1);
}

#[test]
fn out_of_memory_halves_the_batch_and_retries() {
    struct Oom {
        inner: FakeEmbedder,
        limit: usize,
    }
    impl Embedder for Oom {
        fn model(&self) -> &str {
            self.inner.model()
        }
        fn dimension(&self) -> usize {
            self.inner.dimension()
        }
        fn max_chars(&self) -> usize {
            self.inner.max_chars()
        }
        fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
            if texts.len() > self.limit {
                return Err(EmbedError::Runtime("Memory allocation failed".into()));
            }
            self.inner.embed_documents(texts)
        }
        fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
            self.inner.embed_query(text)
        }
    }
    let root = q1_root();
    let idx = Temp::new("oom-idx");
    let mut store = open_indexed(root.path(), &idx.path().join("a.db"));
    let mut embedder = Oom {
        inner: FakeEmbedder::new(DIM),
        limit: 3,
    };
    let options = ace_engine::embed::EmbedOptions {
        batch: ace_core::embedding::BatchSize::Fixed(16),
        write_batch: 4096,
        sort_by_length: true,
    };
    let report = ace_engine::embed::embed_project_with(
        &mut store,
        &mut embedder,
        false,
        &options,
        &mut Recorder::default(),
    )
    .expect("embed");
    assert_eq!(report.batch_size, 2);
    assert_eq!(
        store.embedding_status().unwrap().embedded,
        report.outcome.total
    );
}

#[test]
fn embed_options_follow_flag_then_config_then_environment() {
    let from_env = embed_with(
        |s| {
            s.env_batch_size = Some("8".into());
            s.env_write_batch_size = Some("64".into());
            s.env_dtype = Some("fp32".into());
        },
        EmbedRequest::default(),
    );
    assert_eq!(from_env["batchSize"], 8);
    assert_eq!(from_env["writeBatchSize"], 64);
    assert_eq!(from_env["dtype"], "fp32");
    assert_eq!(from_env["device"], "cpu");
    let from_flag = embed_with(
        |s| s.env_batch_size = Some("8".into()),
        EmbedRequest {
            batch_size: Some("2".into()),
            dtype: Some("q8".into()),
            ..EmbedRequest::default()
        },
    );
    assert_eq!(from_flag["batchSize"], 2);
    assert_eq!(from_flag["dtype"], "q8");
    assert_eq!(from_flag["writeBatchSize"], 4096);
    assert_eq!(from_flag["profile"], false);
    assert!(from_flag["timings"]["writeMs"].is_number());
}

#[test]
fn bad_embed_options_are_usage_errors() {
    let root = q1_root();
    let idx = Temp::new("bad-idx");
    let cache = Temp::new("bad-cache");
    let env = run_env(idx.path(), true, cache.path());
    let fail = |command: EmbedRequest| {
        commands::run_with(
            &request(root.path(), Command::Embed(command)),
            root.path(),
            &env,
            &DefaultLoader,
            &mut Recorder::default(),
        )
        .expect_err("usage error")
    };
    let error = fail(EmbedRequest {
        batch_size: Some("0".into()),
        ..EmbedRequest::default()
    });
    assert_eq!(error.code, ErrorCode::Usage);
    assert!(error.message.contains("1 to 4096"), "{}", error.message);
    let error = fail(EmbedRequest {
        device: Some("tpu".into()),
        ..EmbedRequest::default()
    });
    assert_eq!(error.code, ErrorCode::Usage);
    let error = fail(EmbedRequest {
        dtype: Some("int3".into()),
        ..EmbedRequest::default()
    });
    assert_eq!(error.code, ErrorCode::Usage);
}

#[test]
fn a_config_file_supplies_embed_options_below_flags() {
    let root = q1_root();
    root.write(
        ".ace.json",
        "{\"embedBatchSize\": 5, \"embedDtype\": \"fp32\"}\n",
    );
    let idx = Temp::new("cfg-idx");
    let cache = Temp::new("cfg-cache");
    let env = run_env(idx.path(), true, cache.path());
    let data = commands::run_with(
        &request(root.path(), Command::Embed(EmbedRequest::default())),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("embed")
    .data;
    assert_eq!(data["batchSize"], 5);
    assert_eq!(data["dtype"], "fp32");
    // A non-q8 index records its precision; `stats` reports it.
    let stats = commands::run_with(
        &request(root.path(), Command::Stats),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("stats");
    assert_eq!(stats.data["vectors"]["dtype"], "fp32");
}

#[test]
fn benchmark_times_every_combination_without_touching_vectors() {
    use ace_core::request::BenchmarkRequest;
    let root = q1_root();
    let idx = Temp::new("bm-idx");
    let cache = Temp::new("bm-cache");
    let env = run_env(idx.path(), true, cache.path());
    let envelope = commands::run_with(
        &request(
            root.path(),
            Command::Benchmark(BenchmarkRequest {
                batch_sizes: vec!["1,4".into()],
                sample_size: Some("6".into()),
                ..BenchmarkRequest::default()
            }),
        ),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("benchmark");
    assert_eq!(envelope.command, "benchmark");
    assert_eq!(envelope.data["results"].as_array().unwrap().len(), 2);
    assert_eq!(envelope.data["recommended"]["device"], "cpu");
    let stats = commands::run_with(
        &request(root.path(), Command::Stats),
        root.path(),
        &env,
        &DefaultLoader,
        &mut Recorder::default(),
    )
    .expect("stats");
    assert_eq!(stats.data["vectors"]["embedded"], 0);
}
