//! Repos' memory rows (plans/query-daemon.md, sections 3 and 12): the allowance order on a
//! synthetic index with vectors, an index too large for the total still answering, five
//! repositories under a total that fits two (idle ones closed least recently used first, busy ones
//! never, a newcomer never refused, the sum of allowances never over the total), the WAL limit
//! with the truncating checkpoint after the last job, and connections that ran a bulk build not
//! being kept.

use super::*;
use ace_core::embedding::build_embed_text;
use ace_core::{SymbolInfo, SymbolKind};
use ace_store::FileRecord;
use ace_store::vectors::{VectorGroup, embed_text_hash};

const DIM: u32 = 64;
const CACHES: u64 = CACHE_KIB * 1024 * POOLED as u64;

/// A scratch directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("ace-repos-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    /// `count` indexes with the same contents: `files` files of two symbols each, every symbol
    /// with a `DIM`-wide vector. The stores are closed, so each file holds all its pages.
    fn indexes(&self, count: usize, files: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|i| {
                let path = self.0.join(format!("index-{i}.db"));
                synthetic_index(&path, files);
                path
            })
            .collect()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn record(relative_path: &str) -> FileRecord {
    FileRecord {
        file_path: format!("/root/{relative_path}"),
        relative_path: relative_path.to_string(),
        file_hash: format!("hash-{relative_path}"),
        total_tokens: 100,
        mtime_ms: 1_700_000_000_123.5,
        size: 4096,
        last_indexed: 1_700_000_000_999,
        parsed: true,
        body: None,
    }
}

fn symbol(name: &str, line_start: u32) -> SymbolInfo {
    SymbolInfo {
        id: None,
        name: name.to_string(),
        kind: SymbolKind::Function,
        line_start,
        line_end: line_start + 2,
        doc_comment: None,
        signature: format!("function {name}()"),
        tokens: 7,
        signature_tokens: 3,
        children: Vec::new(),
        exported: false,
        parent: None,
    }
}

fn synthetic_index(path: &Path, files: usize) {
    let mut store = Store::open(path).unwrap();
    for file in 0..files {
        let symbols = [
            symbol(&format!("alpha{file}"), 1),
            symbol(&format!("beta{file}"), 5),
        ];
        store
            .replace_file(&record(&format!("src/f{file}.ts")), &symbols, &[], &[])
            .unwrap();
    }
    store.ensure_embed_model("fake", DIM, 800).unwrap();
    let pending = store.pending_embed_symbols().unwrap();
    let texts: Vec<String> = pending
        .iter()
        .map(|p| {
            build_embed_text(
                &p.kind,
                &p.name,
                &p.signature,
                p.doc_comment.as_deref(),
                &p.relative_path,
                800,
            )
        })
        .collect();
    let vectors: Vec<Vec<f32>> = (0..texts.len())
        .map(|i| {
            (0..DIM)
                .map(|d| (i as f32 + 1.0) / (d as f32 + 1.0))
                .collect()
        })
        .collect();
    let ids: Vec<[i64; 1]> = pending.iter().map(|p| [p.id]).collect();
    let groups: Vec<VectorGroup<'_>> = texts
        .iter()
        .zip(&vectors)
        .zip(&ids)
        .map(|((text, vector), id)| VectorGroup {
            hash: embed_text_hash(text),
            vector,
            symbol_ids: id,
        })
        .collect();
    store.write_vector_batch("fake", DIM, 800, &groups).unwrap();
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

/// The bytes one of `index`'s repository wants with no limit: its matrix, the caches, the file.
fn wanted(index: &Path, rows: usize) -> u64 {
    matrix_bytes(rows, DIM as usize) + CACHES + file_size(index)
}

/// A lookup: a connection, the matrix through Repos, the connection back.
fn lookup(repos: &Repos, index: &Path) -> Arc<VectorMatrix> {
    let store = repos.checkout(index, None, None).unwrap();
    let matrix = repos
        .matrix(&store)
        .unwrap()
        .expect("the index has vectors");
    repos.checkin(store);
    matrix
}

fn allowance_of(repos: &Repos, index: &Path) -> Allowance {
    repos
        .list()
        .into_iter()
        .find(|info| info.db_path == index)
        .expect("the repository is open")
        .allowance
}

fn open_indexes(repos: &Repos) -> Vec<PathBuf> {
    let mut open: Vec<PathBuf> = repos.list().into_iter().map(|info| info.db_path).collect();
    open.sort();
    open
}

/// The invariant: the open repositories' allowances add up to at most the total, and the report
/// says the same.
fn assert_within_total(repos: &Repos) {
    let memory = repos.memory();
    let sum: u64 = repos.list().iter().map(|info| info.allowance.total()).sum();
    assert_eq!(sum, memory.allotted);
    assert!(memory.allotted <= memory.total, "{memory:?}");
}

#[test]
fn the_allowance_goes_to_the_matrix_then_the_caches_then_the_mapping() {
    let scratch = Scratch::new("order");
    let index = scratch.indexes(1, 20).remove(0);
    let rows = 40;
    let matrix = matrix_bytes(rows, DIM as usize);
    let file = file_size(&index);

    // Room for everything but half the file: the matrix is kept, every connection gets its
    // cache, the rest is mapped.
    let repos = Repos::new(matrix + CACHES + file / 2, "test");
    let store = repos.checkout(&index, None, None).unwrap();
    let limits = store.limits().unwrap();
    assert_eq!(limits.cache_kib, CACHE_KIB);
    assert_eq!(limits.mmap_bytes, file / 2);
    assert_eq!(limits.wal_limit, WAL_LIMIT);
    repos.checkin(store);
    assert_eq!(
        allowance_of(&repos, &index),
        Allowance {
            matrix,
            cache_kib: CACHE_KIB,
            mmap: file / 2
        }
    );
    assert_eq!(lookup(&repos, &index).symbol_ids.len(), rows);
    lookup(&repos, &index);
    assert_eq!(repos.list()[0].matrix_rows, Some(rows));
    assert_eq!(
        (repos.stats().matrix_decodes, repos.stats().matrix_reuses),
        (1, 1)
    );
    assert_within_total(&repos);

    // Room for the matrix and a little: SQLite's default cache, the little mapped.
    let repos = Repos::new(matrix + 4096, "test");
    let store = repos.checkout(&index, None, None).unwrap();
    assert_eq!(store.limits().unwrap().cache_kib, DEFAULT_CACHE_KIB);
    repos.checkin(store);
    assert_eq!(
        allowance_of(&repos, &index),
        Allowance {
            matrix,
            cache_kib: DEFAULT_CACHE_KIB,
            mmap: 4096
        }
    );
    lookup(&repos, &index);
    assert_eq!(repos.list()[0].matrix_rows, Some(rows));
}

#[test]
fn an_index_too_large_for_the_total_still_answers() {
    let scratch = Scratch::new("oversized");
    let index = scratch.indexes(1, 20).remove(0);
    let rows = 40;
    let matrix = matrix_bytes(rows, DIM as usize);

    // Less than the matrix: not kept (decoded per query), what there is is mapped.
    let repos = Repos::new(matrix - 1, "test");
    for _ in 0..3 {
        assert_eq!(lookup(&repos, &index).symbol_ids.len(), rows);
    }
    assert_eq!(repos.list()[0].matrix_rows, None);
    assert_eq!(
        (repos.stats().matrix_decodes, repos.stats().matrix_reuses),
        (3, 0)
    );
    assert_eq!(allowance_of(&repos, &index).matrix, 0);
    assert_within_total(&repos);

    // A zero total: nothing extra at all, and still served.
    let repos = Repos::new(0, "test");
    assert_eq!(lookup(&repos, &index).symbol_ids.len(), rows);
    assert_eq!(allowance_of(&repos, &index).total(), 0);
    let store = repos.checkout(&index, None, None).unwrap();
    assert_eq!(store.limits().unwrap().mmap_bytes, 0);
    repos.checkin(store);
}

/// Section 12: five repositories under a total that fits two.
#[test]
fn five_repositories_under_a_total_that_fits_two() {
    let scratch = Scratch::new("five");
    let indexes = scratch.indexes(5, 20);
    let want = wanted(&indexes[0], 40);
    let repos = Repos::new(2 * want + want / 2, "test");

    lookup(&repos, &indexes[0]);
    lookup(&repos, &indexes[1]);
    assert_eq!(
        open_indexes(&repos),
        vec![indexes[0].clone(), indexes[1].clone()]
    );
    assert_eq!(allowance_of(&repos, &indexes[0]).total(), want);
    assert_within_total(&repos);

    // A third: the least recently used idle one (0) closes, its in-use mark with it.
    lookup(&repos, &indexes[2]);
    assert_eq!(
        open_indexes(&repos),
        vec![indexes[1].clone(), indexes[2].clone()]
    );
    assert_eq!(repos.stats().evictions, 1);
    assert!(
        ace_store::in_use::lock_for_delete(&indexes[0])
            .unwrap()
            .is_some(),
        "the closed repository still holds its in-use mark"
    );
    assert_within_total(&repos);

    // Using 1 again makes 2 the least recently used.
    lookup(&repos, &indexes[1]);
    lookup(&repos, &indexes[3]);
    assert_eq!(
        open_indexes(&repos),
        vec![indexes[1].clone(), indexes[3].clone()]
    );
    lookup(&repos, &indexes[4]);
    assert_eq!(
        open_indexes(&repos),
        vec![indexes[3].clone(), indexes[4].clone()]
    );
    assert_eq!(repos.stats().evictions, 3);
    assert_within_total(&repos);

    // Every repository answers, whichever is open.
    for index in &indexes {
        assert_eq!(lookup(&repos, index).symbol_ids.len(), 40);
        assert_within_total(&repos);
    }
}

#[test]
fn a_busy_repository_is_never_closed_and_a_newcomer_is_never_refused() {
    let scratch = Scratch::new("busy");
    let indexes = scratch.indexes(3, 20);
    let want = wanted(&indexes[0], 40);
    let repos = Repos::new(2 * want + want / 2, "test");

    let first = repos.checkout(&indexes[0], None, None).unwrap();
    let second = repos.checkout(&indexes[1], None, None).unwrap();
    // Both in use: the third gets what is left (half a share) and still answers.
    assert_eq!(lookup(&repos, &indexes[2]).symbol_ids.len(), 40);
    assert_eq!(repos.stats().evictions, 0);
    assert_eq!(repos.memory().open, 3);
    let third = allowance_of(&repos, &indexes[2]);
    assert!(third.total() <= want / 2, "{third:?}");
    assert_within_total(&repos);
    repos.checkin(first);
    repos.checkin(second);
}

#[test]
fn the_sum_of_allowances_stays_within_the_total_under_concurrent_lookups() {
    let scratch = Scratch::new("concurrent");
    let indexes = Arc::new(scratch.indexes(5, 10));
    let want = wanted(&indexes[0], 20);
    let repos = Arc::new(Repos::new(2 * want + want / 3, "test"));
    let threads: Vec<_> = (0..4)
        .map(|thread| {
            let (repos, indexes) = (Arc::clone(&repos), Arc::clone(&indexes));
            std::thread::spawn(move || {
                for step in 0..40 {
                    let index = &indexes[(thread * 7 + step * 3) % indexes.len()];
                    assert_eq!(lookup(&repos, index).symbol_ids.len(), 20);
                    // The listing and the report are two snapshots while other threads move
                    // allowances, so only the report's own bound is checked here; both agree
                    // once the threads have ended.
                    let memory = repos.memory();
                    assert!(memory.allotted <= memory.total, "{memory:?}");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_within_total(&repos);
}

fn wal_size(index: &Path) -> u64 {
    let mut name = index.as_os_str().to_os_string();
    name.push("-wal");
    std::fs::metadata(PathBuf::from(name)).map_or(0, |metadata| metadata.len())
}

#[test]
fn the_last_job_over_the_wal_limit_checkpoints_and_truncates() {
    let scratch = Scratch::new("wal");
    let index = scratch.indexes(1, 2).remove(0);
    let limit = 64 * 1024;
    let repos = Repos::new(1 << 30, "test").with_wal_limit(limit);

    let mut writer = repos.checkout(&index, None, None).unwrap();
    assert_eq!(writer.limits().unwrap().wal_limit, limit);
    let reader = repos.checkout(&index, None, None).unwrap();
    writer
        .set_meta("bench-filler", &"x".repeat(1024 * 1024))
        .unwrap();
    assert!(wal_size(&index) > limit, "the write grew the WAL");

    // Not the last connection back: nothing happens (the negative control).
    repos.checkin(writer);
    assert!(wal_size(&index) > limit);
    assert_eq!(repos.stats().wal_checkpoints, 0);

    // The last one back finds the WAL over the limit and truncates it.
    repos.checkin(reader);
    assert_eq!(wal_size(&index), 0);
    assert_eq!(repos.stats().wal_checkpoints, 1);

    // Under the limit: no checkpoint.
    lookup(&repos, &index);
    assert_eq!(repos.stats().wal_checkpoints, 1);
}

#[test]
fn a_connection_that_ran_a_bulk_build_is_not_kept() {
    let scratch = Scratch::new("bulk");
    let index = scratch.indexes(1, 2).remove(0);
    let repos = Repos::new(1 << 30, "test");

    // The negative control: a connection that only read is kept and handed out again.
    let reader = repos.checkout(&index, None, None).unwrap();
    assert!(!reader.ran_bulk_build());
    repos.checkin(reader);
    let again = repos.checkout(&index, None, None).unwrap();
    assert_eq!(repos.stats().connections_opened, 1);

    // A bulk build (rolled back here) marks its connection, which is closed when it comes back.
    let mut builder = again;
    drop(builder.begin_bulk().unwrap());
    assert!(builder.ran_bulk_build());
    repos.checkin(builder);
    let next = repos.checkout(&index, None, None).unwrap();
    assert!(!next.ran_bulk_build());
    assert_eq!(repos.stats().connections_opened, 2);
    repos.checkin(next);
}

/// Stage 3: a repository gets a watch once a walk found enough files, and loses it when it is
/// closed; with watching off, or below the minimum, it never gets one.
#[test]
fn a_watch_starts_after_a_large_enough_walk_and_ends_with_close() {
    let scratch = Scratch::new("watch");
    let root = scratch.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let index = scratch.indexes(1, 2).remove(0);
    let settings = WatchSettings {
        min_files: 10,
        ..WatchSettings::default()
    };
    let repos = Arc::new(Repos::new(1 << 30, "test").with_watching(settings));
    let store = repos.checkout(&index, None, None).unwrap();
    repos.walked(&index, &root, 9);
    assert!(repos.watch(&index, &root).is_none());
    repos.walked(&index, &root, 10);
    let watch = repos.watch(&index, &root).expect("a watch");
    assert_eq!(watch.root(), root);
    repos.checkin(store);
    drop(repos.close(std::slice::from_ref(&index), None).unwrap());
    assert!(repos.watch(&index, &root).is_none());

    let off = Repos::new(1 << 30, "test").with_watching(WatchSettings {
        enabled: false,
        ..settings
    });
    let store = off.checkout(&index, None, None).unwrap();
    off.walked(&index, &root, 1000);
    assert!(off.watch(&index, &root).is_none());
    off.checkin(store);
}

/// Whether some host holds `index`'s in-use mark.
fn marked(index: &Path) -> bool {
    ace_store::in_use::lock_for_delete(index).is_err()
}

/// Roadmap 1.1: idle time counts from the last connection given back; once it has passed the
/// repository is released (connections, matrix, in-use mark) and the next lookup opens it anew.
#[test]
fn an_idle_repository_is_released_after_its_idle_time() {
    let scratch = Scratch::new("idle");
    let index = scratch.indexes(1, 2).remove(0);
    let repos = Repos::new(1 << 30, "test");
    assert_eq!(repos.idle_release, IDLE_RELEASE);

    lookup(&repos, &index);
    let used = Instant::now();
    assert!(marked(&index));
    assert_eq!(repos.release_idle(used + IDLE_RELEASE / 2, &[]), 0);
    assert_eq!(open_indexes(&repos), vec![index.clone()]);

    // Measured from the end of the last use: a connection given back later restarts the time.
    let store = repos.checkout(&index, None, None).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    repos.checkin(store);
    let given_back = Instant::now();
    assert_eq!(
        repos.release_idle(given_back - Duration::from_millis(1), &[]),
        0
    );

    assert_eq!(repos.release_idle(given_back + IDLE_RELEASE, &[]), 1);
    assert!(open_indexes(&repos).is_empty());
    assert!(
        !marked(&index),
        "the released repository still holds its in-use mark"
    );
    assert_eq!(repos.stats().idle_releases, 1);
    assert_eq!(repos.stats().evictions, 0);

    // The next lookup opens it again, with a new connection and its mark.
    assert_eq!(lookup(&repos, &index).symbol_ids.len(), 4);
    assert_eq!(repos.stats().repos_opened, 2);
    assert!(marked(&index));
}

/// A repository with a connection handed out, or with a running job on it, is not released however
/// long ago it was last used; another repository idle meanwhile is.
#[test]
fn a_busy_repository_stays_open_while_an_idle_one_is_released() {
    let scratch = Scratch::new("idle-busy");
    let indexes = scratch.indexes(2, 2);
    let repos = Repos::new(1 << 30, "test");
    let far = Instant::now() + Duration::from_secs(3600);

    let held = repos.checkout(&indexes[0], None, None).unwrap();
    lookup(&repos, &indexes[1]);
    assert_eq!(repos.release_idle(far, &[]), 1);
    assert_eq!(open_indexes(&repos), vec![indexes[0].clone()]);
    // The busy one is untouched: its connection still answers and its mark is held.
    assert!(held.embedding_status().unwrap().model.is_some());
    assert!(marked(&indexes[0]));
    repos.checkin(held);

    // Back in the pool, but a running job names its index: still kept.
    assert_eq!(
        repos.release_idle(far, std::slice::from_ref(&indexes[0])),
        0
    );
    assert_eq!(open_indexes(&repos), vec![indexes[0].clone()]);
    assert_eq!(repos.release_idle(far, &[]), 1);
    assert!(open_indexes(&repos).is_empty());
    assert_eq!(repos.stats().idle_releases, 2);
}

/// Between the repository leaving the table and its in-use mark being dropped, a job that needs it
/// waits; it then opens the repository anew and gets a working connection.
#[test]
fn nothing_reopens_a_repository_while_it_is_being_released() {
    let scratch = Scratch::new("idle-teardown");
    let index = scratch.indexes(1, 2).remove(0);
    let repos = Arc::new(Repos::new(1 << 30, "test"));
    lookup(&repos, &index);

    let detached = repos.detach_idle(Instant::now() + IDLE_RELEASE, &[]);
    assert_eq!(detached.len(), 1);
    assert!(open_indexes(&repos).is_empty());
    assert!(marked(&index), "the mark is dropped last");
    let (sender, receiver) = std::sync::mpsc::channel();
    let job = {
        let (repos, index) = (Arc::clone(&repos), index.clone());
        std::thread::spawn(move || {
            let store = repos.checkout(&index, None, None);
            sender.send(()).unwrap();
            let store = store.unwrap();
            let status = store.embedding_status().unwrap();
            repos.checkin(store);
            status
        })
    };
    assert!(
        receiver.recv_timeout(Duration::from_millis(300)).is_err(),
        "a checkout went through while the repository was being released"
    );
    repos.finish_release(&detached);
    receiver.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(job.join().unwrap().model.is_some());
    assert_eq!(repos.stats().repos_opened, 2);
    assert_eq!(repos.stats().idle_releases, 1);
    assert!(marked(&index));
}

/// Checkouts racing idle releases (idle time zero, so every pause between lookups is a release):
/// each either keeps the repository open or opens it anew, and always gets a connection that
/// answers while the in-use mark is held.
#[test]
fn checkouts_racing_idle_releases_always_get_a_working_connection() {
    let scratch = Scratch::new("idle-race");
    let index = Arc::new(scratch.indexes(1, 2).remove(0));
    let repos = Arc::new(Repos::new(1 << 30, "test").with_idle_release(Duration::ZERO));
    let done = Arc::new(AtomicU64::new(0));
    let sweeper = {
        let (repos, done) = (Arc::clone(&repos), Arc::clone(&done));
        std::thread::spawn(move || {
            while done.load(Ordering::SeqCst) < 4 {
                repos.release_idle(Instant::now(), &[]);
                std::thread::yield_now();
            }
        })
    };
    let jobs: Vec<_> = (0..4)
        .map(|_| {
            let (repos, index, done) = (Arc::clone(&repos), Arc::clone(&index), Arc::clone(&done));
            std::thread::spawn(move || {
                for _ in 0..40 {
                    let store = repos.checkout(&index, None, None).unwrap();
                    assert!(
                        marked(&index),
                        "a connection was handed out without the mark"
                    );
                    assert!(store.embedding_status().unwrap().model.is_some());
                    let matrix = repos.matrix(&store).unwrap().expect("vectors");
                    assert_eq!(matrix.symbol_ids.len(), 4);
                    repos.checkin(store);
                }
                done.fetch_add(1, Ordering::SeqCst);
            })
        })
        .collect();
    for job in jobs {
        job.join().unwrap();
    }
    sweeper.join().unwrap();
    repos.release_idle(Instant::now(), &[]);
    let stats = repos.stats();
    assert!(stats.idle_releases >= 1, "{stats:?}");
    assert_eq!(stats.repos_opened, stats.idle_releases);
    assert!(open_indexes(&repos).is_empty());
    assert!(!marked(&index));
}

/// The daemon's housekeeping drives the release: with `ACE_DAEMON_REPO_IDLE_MS` short, a
/// repository the core opened is gone soon after its last use, and its mark with it.
#[test]
fn the_daemon_releases_idle_repositories_in_its_housekeeping() {
    use crate::test_support::{self, TestDaemon, UNIX, quick_settings};
    let scratch = test_support::Scratch::new("idle-daemon");
    let indexes = Scratch::new("idle-daemon-index");
    let index = indexes.indexes(1, 2).remove(0);
    let mut vars = ace_engine::commands::EnvVars::new();
    vars.insert("ACE_DAEMON_REPO_IDLE_MS".to_string(), "50".to_string());
    let settings = crate::CoreSettings::from_vars(&vars);
    assert_eq!(settings.repo_idle, Duration::from_millis(50));
    let daemon = TestDaemon::start(&scratch, quick_settings(UNIX), settings);
    let repos = &daemon.core.runner.repos;
    lookup(repos, &index);
    // Counted once the release is complete (the repository leaves the list before that).
    test_support::eventually("the idle repository is released", || {
        daemon.core.report().repos.idle_releases == 1
    });
    assert!(repos.list().is_empty());
    assert!(!marked(&index));
}

/// Windows: a watched repository's parent folder cannot be renamed while the repository is open
/// (step 3.3); after the idle release it can.
#[cfg(windows)]
#[test]
fn after_the_idle_release_a_parent_of_the_watched_root_can_be_renamed() {
    let scratch = Scratch::new("idle-rename");
    let parent = scratch.0.join("parent");
    let root = parent.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.ts"), "export const a = 1;\n").unwrap();
    let index = scratch.indexes(1, 2).remove(0);
    let repos = Repos::new(1 << 30, "test").with_watching(WatchSettings {
        min_files: 1,
        ..WatchSettings::default()
    });
    let store = repos.checkout(&index, None, None).unwrap();
    repos.walked(&index, &root, 1);
    assert!(repos.watch(&index, &root).is_some());
    repos.checkin(store);

    let renamed = scratch.0.join("renamed");
    assert!(
        std::fs::rename(&parent, &renamed).is_err(),
        "the negative control: the watch holds the parent folder"
    );
    assert_eq!(repos.release_idle(Instant::now() + IDLE_RELEASE, &[]), 1);
    // The watch's directory handle is closed on the watcher's own thread, just after.
    crate::test_support::eventually("the parent folder can be renamed", || {
        std::fs::rename(&parent, &renamed).is_ok()
    });
}
