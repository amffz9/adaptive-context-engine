//! Repos: each repository's index kept open, and its expensive data kept in memory within a budget.
//!
//! Per index file: up to [`POOLED`] idle connections (more are opened when every kept one is in
//! use, and closed when they come back), the decoded vector matrix with the generation it was read
//! at, and an allowance out of the core's memory total. The allowance goes, in this order, to the
//! matrix, to [`CACHE_KIB`] of page cache per pooled connection, and to a memory mapping of up to
//! the file's size (step 1.3 measured the mapping as the gain on a large index). What does not fit
//! is not given: no kept matrix, SQLite's default cache, no mapping. A repository is never refused.
//!
//! An open repository holds the index's in-use mark (a shared lock on `<index>-open`), so a
//! deleting command run elsewhere deletes nothing while the core has the index open. A deleting
//! command run in the core first [`Repos::close`]s the repositories it deletes: every connection
//! comes back and is closed, the mark and the matrix are dropped, and the repositories stay
//! closed (a job that needs one waits) until the deletion is done.

use crate::repos_allowance::{Allowance, plan_allowance};
use ace_core::work::{Cancelled, WorkToken};
use ace_store::vectors::{MatrixRead, VectorMatrix};
use ace_store::{Generation, InUseMark, Store, StoreError, StoreResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Idle connections kept per repository.
pub const POOLED: usize = 4;
/// Page cache per pooled connection, in KiB (8 MiB).
pub const CACHE_KIB: u64 = 8 * 1024;
/// SQLite's default page cache (`-2000`), used when the allowance has no room for [`CACHE_KIB`].
pub const DEFAULT_CACHE_KIB: u64 = 2000;
/// Time between two looks while a repository is closed or its connections come back.
const STEP: Duration = Duration::from_millis(20);

/// A decoded matrix and the generation of the snapshot it came from.
#[derive(Debug, Clone)]
struct KeptMatrix {
    generation: Generation,
    matrix: Arc<VectorMatrix>,
}

/// The file at the path, to notice an index replaced from outside (Unix only: Windows refuses to
/// replace or delete an open file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

fn identity(path: &Path) -> Option<FileIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        Some(FileIdentity {})
    }
}

#[derive(Debug)]
struct RepoState {
    idle: Vec<Store>,
    /// Connections handed out and not yet back.
    out: usize,
    matrix: Option<KeptMatrix>,
    allowance: Allowance,
    /// The per-repository cap (`.ace.json` `daemonCacheMb`), in bytes.
    cap: Option<u64>,
    identity: Option<FileIdentity>,
    last_used: Instant,
    /// The index's in-use mark, held while the repository is open.
    mark: Option<InUseMark>,
    /// Closed by [`Repos::close`]: a job that still has this entry starts again.
    closed: bool,
}

/// One open repository.
#[derive(Debug)]
struct Repo {
    db_path: PathBuf,
    state: Mutex<RepoState>,
    /// Held while the matrix is read, so concurrent queries decode it once.
    decoding: Mutex<()>,
}

impl Repo {
    fn state(&self) -> MutexGuard<'_, RepoState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts for the trace report and the tests.
#[derive(Debug, Default)]
struct Counters {
    repos_opened: AtomicU64,
    connections_opened: AtomicU64,
    matrix_decodes: AtomicU64,
    matrix_reuses: AtomicU64,
    reopened: AtomicU64,
}

/// What Repos has done so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReposStats {
    pub repos_opened: u64,
    pub connections_opened: u64,
    pub matrix_decodes: u64,
    pub matrix_reuses: u64,
    /// Repositories whose connections were closed and reopened (schema changed, file replaced).
    pub reopened: u64,
}

/// One repository as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    pub db_path: PathBuf,
    pub idle: usize,
    pub out: usize,
    pub matrix_rows: Option<usize>,
    pub allowance: Allowance,
}

/// The open repositories and the ones being closed or opened.
#[derive(Debug, Default)]
struct Table {
    repos: HashMap<PathBuf, Arc<Repo>>,
    /// Index files being closed for a deletion, with how many deletions close each.
    closing: HashMap<PathBuf, usize>,
    /// Index files a job is opening outside the lock, with how many.
    opening: HashMap<PathBuf, usize>,
}

/// Every open repository.
#[derive(Debug)]
pub struct Repos {
    /// The memory total for matrices, caches and mappings, in bytes.
    total: u64,
    /// How the host names itself in an index's in-use mark (`ace mcp`).
    role: String,
    table: Mutex<Table>,
    /// Signalled when a closing or an opening ends.
    changed: Condvar,
    counters: Counters,
}

/// A repository's first connection and the in-use mark taken before it.
struct Opened {
    store: Store,
    mark: Option<InUseMark>,
}

/// Repositories closed for a deletion; dropping it lets jobs open them again.
#[derive(Debug)]
pub struct Closed {
    repos: Arc<Repos>,
    indexes: Vec<PathBuf>,
}

impl Drop for Closed {
    fn drop(&mut self) {
        self.repos.end_closing(&self.indexes);
    }
}

/// One wait step for `token`: ticks it, or `Err` when it is cancelled.
fn step(token: Option<&WorkToken>) -> Result<(), Cancelled> {
    match token {
        Some(token) if token.is_cancelled() => Err(Cancelled),
        Some(token) => {
            token.tick();
            Ok(())
        }
        None => Ok(()),
    }
}

impl Repos {
    /// Repositories sharing `total` bytes (`ACE_DAEMON_CACHE_MB`), whose in-use marks name the
    /// host `role`.
    pub fn new(total: u64, role: &str) -> Repos {
        Repos {
            total,
            role: role.to_string(),
            table: Mutex::new(Table::default()),
            changed: Condvar::new(),
            counters: Counters::default(),
        }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits on the table's signal for one step.
    fn wait<'a>(&self, table: MutexGuard<'a, Table>) -> MutexGuard<'a, Table> {
        self.changed
            .wait_timeout(table, STEP)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    fn open_store(&self, db_path: &Path) -> StoreResult<Store> {
        let store = Store::open(db_path)?;
        self.counters
            .connections_opened
            .fetch_add(1, Ordering::Relaxed);
        Ok(store)
    }

    /// A connection to `db_path`: a kept one when one is idle, else a new one (never refused,
    /// never waited for). A kept one is checked first: when the stored schema is not this
    /// build's, or (Unix) the file at the path is another file, every idle connection of the
    /// repository is closed and its matrix dropped, and a new connection goes through the
    /// store's normal open. `cap` is the repository's own limit in bytes. While the repository
    /// is closed for a deletion this waits, ticking `token`, and fails as cancelled when `token`
    /// is.
    pub fn checkout(
        &self,
        db_path: &Path,
        cap: Option<u64>,
        token: Option<&WorkToken>,
    ) -> StoreResult<Store> {
        let (repo, store, allowance) = loop {
            let (repo, fresh) = self.repo(db_path, cap, token)?;
            let mut state = repo.state();
            if state.closed {
                // Closed between finding it and here: wait for the deletion, then open anew.
                continue;
            }
            state.last_used = Instant::now();
            let mut store = fresh;
            if store.is_none() {
                while let Some(kept) = state.idle.pop() {
                    if kept.schema_current().unwrap_or(false) && identity(db_path) == state.identity
                    {
                        store = Some(kept);
                        break;
                    }
                    state.idle.clear();
                    state.matrix = None;
                    self.counters.reopened.fetch_add(1, Ordering::Relaxed);
                }
            }
            state.out += 1;
            let allowance = state.allowance;
            drop(state);
            break (repo, store, allowance);
        };
        let store = match store {
            Some(store) => store,
            None => match self.open_store(db_path) {
                Ok(store) => {
                    repo.state().identity = identity(db_path);
                    store
                }
                Err(error) => {
                    repo.state().out -= 1;
                    return Err(error);
                }
            },
        };
        store.set_memory(allowance.cache_kib, allowance.mmap)?;
        Ok(store)
    }

    /// Takes a connection back: unbinds it from its job, and keeps it when it is idle (no open
    /// transaction) and fewer than [`POOLED`] are kept; otherwise closes it.
    pub fn checkin(&self, mut store: Store) {
        let Some(repo) = self.table().repos.get(store.path()).cloned() else {
            return;
        };
        let reusable = store.bind(None).is_ok() && store.is_idle();
        let mut state = repo.state();
        state.out = state.out.saturating_sub(1);
        if reusable && state.idle.len() < POOLED {
            state.idle.push(store);
        }
    }

    /// The open repository for `db_path`, opening it (and a first connection, returned) when it
    /// is not open: it takes the index's in-use mark, then its allowance is planned from what the
    /// total leaves after the other repositories, closing idle ones least recently used first
    /// when that is not enough. Waits while the repository is closed for a deletion, or a
    /// deleting command elsewhere holds the index's mark.
    fn repo(
        &self,
        db_path: &Path,
        cap: Option<u64>,
        token: Option<&WorkToken>,
    ) -> StoreResult<(Arc<Repo>, Option<Store>)> {
        loop {
            let mut table = self.table();
            while table.closing.contains_key(db_path) {
                step(token).map_err(|Cancelled| StoreError::Cancelled)?;
                table = self.wait(table);
            }
            if let Some(repo) = table.repos.get(db_path).cloned() {
                return Ok((repo, None));
            }
            *table.opening.entry(db_path.to_path_buf()).or_default() += 1;
            drop(table);
            let opened = self.open_marked(db_path);
            let mut table = self.table();
            if let Some(count) = table.opening.get_mut(db_path) {
                *count -= 1;
                if *count == 0 {
                    table.opening.remove(db_path);
                }
            }
            self.changed.notify_all();
            let Some(opened) = opened? else {
                // A deleting command elsewhere holds the mark: wait for it to finish.
                drop(table);
                step(token).map_err(|Cancelled| StoreError::Cancelled)?;
                std::thread::sleep(STEP);
                continue;
            };
            if table.closing.contains_key(db_path) {
                continue;
            }
            return Ok(self.insert(table, db_path, cap, opened));
        }
    }

    /// Takes the in-use mark of `db_path` and opens a first connection; `None` while a deleting
    /// command holds the mark. Without a mark (a directory that cannot hold one) the connection
    /// is opened all the same. An open that would recover a damaged file is retried without this
    /// host's own mark in the way.
    fn open_marked(&self, db_path: &Path) -> StoreResult<Option<Opened>> {
        let mark = match InUseMark::try_take(db_path, &self.role) {
            Ok(Some(mark)) => Some(mark),
            Ok(None) => return Ok(None),
            Err(_) => None,
        };
        match self.open_store(db_path) {
            Ok(store) => Ok(Some(Opened { store, mark })),
            Err(StoreError::InUse(_)) if mark.is_some() => {
                drop(mark);
                let store = self.open_store(db_path)?;
                let mark = InUseMark::try_take(db_path, &self.role).ok().flatten();
                Ok(Some(Opened { store, mark }))
            }
            Err(error) => Err(error),
        }
    }

    /// Adds the repository for `db_path`, `opened` with its first connection and mark, unless
    /// another job added it meanwhile (then that connection serves as a temporary one).
    fn insert(
        &self,
        mut table: MutexGuard<'_, Table>,
        db_path: &Path,
        cap: Option<u64>,
        opened: Opened,
    ) -> (Arc<Repo>, Option<Store>) {
        let Opened { store, mark } = opened;
        if let Some(repo) = table.repos.get(db_path).cloned() {
            return (repo, Some(store));
        }
        let need = matrix_need(&store);
        let file_size = std::fs::metadata(db_path).map_or(0, |m| m.len());
        let wanted = plan_allowance(cap.unwrap_or(u64::MAX), need, file_size).total();
        let mut free = self.free(&table.repos);
        while free < wanted.min(self.total) {
            let Some(victim) = least_recently_used_idle(&table.repos) else {
                break;
            };
            table.repos.remove(&victim);
            free = self.free(&table.repos);
        }
        let allowance = plan_allowance(free.min(cap.unwrap_or(u64::MAX)), need, file_size);
        let repo = Arc::new(Repo {
            db_path: db_path.to_path_buf(),
            state: Mutex::new(RepoState {
                idle: Vec::new(),
                out: 0,
                matrix: None,
                allowance,
                cap,
                identity: identity(db_path),
                last_used: Instant::now(),
                mark,
                closed: false,
            }),
            decoding: Mutex::new(()),
        });
        table.repos.insert(db_path.to_path_buf(), Arc::clone(&repo));
        self.counters.repos_opened.fetch_add(1, Ordering::Relaxed);
        (repo, Some(store))
    }

    /// Closes the repositories of `indexes` for a deletion: no job opens them again until the
    /// returned [`Closed`] is dropped; once every connection handed out has come back (the caller
    /// has cancelled the jobs using them), all are closed and the in-use marks and matrices
    /// dropped. Waiting ticks `token`; `Err` when it is cancelled (nothing stays closed).
    pub fn close(
        self: &Arc<Self>,
        indexes: &[PathBuf],
        token: Option<&WorkToken>,
    ) -> Result<Closed, Cancelled> {
        let closed = Closed {
            repos: Arc::clone(self),
            indexes: indexes.to_vec(),
        };
        let mut table = self.table();
        for index in indexes {
            *table.closing.entry(index.clone()).or_default() += 1;
        }
        while indexes
            .iter()
            .any(|index| table.opening.contains_key(index))
        {
            step(token)?;
            table = self.wait(table);
        }
        let repos: Vec<Arc<Repo>> = indexes
            .iter()
            .filter_map(|index| table.repos.get(index).cloned())
            .collect();
        drop(table);
        for repo in &repos {
            loop {
                let mut state = repo.state();
                if state.out == 0 {
                    state.closed = true;
                    state.idle.clear();
                    state.matrix = None;
                    state.mark = None;
                    break;
                }
                drop(state);
                step(token)?;
                std::thread::sleep(STEP);
            }
        }
        let mut table = self.table();
        for index in indexes {
            table.repos.remove(index);
        }
        Ok(closed)
    }

    /// Ends one closing of `indexes`.
    fn end_closing(&self, indexes: &[PathBuf]) {
        let mut table = self.table();
        for index in indexes {
            if let Some(count) = table.closing.get_mut(index) {
                *count -= 1;
                if *count == 0 {
                    table.closing.remove(index);
                }
            }
        }
        drop(table);
        self.changed.notify_all();
    }

    /// What the total leaves after every open repository's allowance.
    fn free(&self, repos: &HashMap<PathBuf, Arc<Repo>>) -> u64 {
        let used: u64 = repos
            .values()
            .map(|repo| repo.state().allowance.total())
            .sum();
        self.total.saturating_sub(used)
    }

    /// The vector matrix for `store`'s index: the kept one while the generation read in the same
    /// transaction is unchanged, else decoded afresh and kept when the allowance has room (an
    /// index without a generation never has its matrix kept).
    pub fn matrix(&self, store: &Store) -> StoreResult<Option<Arc<VectorMatrix>>> {
        let Some(repo) = self.table().repos.get(store.path()).cloned() else {
            return Ok(store.load_vector_matrix()?.map(Arc::new));
        };
        let _decoding = repo.decoding.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = repo.state().matrix.clone();
        match store.load_vector_matrix_unless(kept.as_ref().map(|kept| &kept.generation))? {
            MatrixRead::Unchanged => {
                self.counters.matrix_reuses.fetch_add(1, Ordering::Relaxed);
                Ok(kept.map(|kept| kept.matrix))
            }
            MatrixRead::NoVectors => {
                repo.state().matrix = None;
                Ok(None)
            }
            MatrixRead::Decoded(decoded) => {
                self.counters.matrix_decodes.fetch_add(1, Ordering::Relaxed);
                let matrix = Arc::new(decoded.matrix);
                self.keep_matrix(&repo, &matrix, decoded.generation);
                Ok(Some(matrix))
            }
        }
    }

    /// Keeps `matrix` for `repo` when its allowance, replanned for this matrix's size, has room.
    fn keep_matrix(&self, repo: &Repo, matrix: &Arc<VectorMatrix>, generation: Option<Generation>) {
        let bytes = matrix_bytes(matrix.symbol_ids.len(), matrix.dim);
        let file_size = std::fs::metadata(&repo.db_path).map_or(0, |m| m.len());
        let others: u64 = {
            let table = self.table();
            table
                .repos
                .values()
                .filter(|other| !std::ptr::eq(other.as_ref(), repo))
                .map(|other| other.state().allowance.total())
                .sum()
        };
        let mut state = repo.state();
        let budget = self
            .total
            .saturating_sub(others)
            .min(state.cap.unwrap_or(u64::MAX));
        state.allowance = plan_allowance(budget, bytes, file_size);
        state.matrix = match generation {
            Some(generation) if state.allowance.matrix >= bytes && bytes > 0 => Some(KeptMatrix {
                generation,
                matrix: Arc::clone(matrix),
            }),
            _ => None,
        };
    }

    pub fn stats(&self) -> ReposStats {
        let read = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        ReposStats {
            repos_opened: read(&self.counters.repos_opened),
            connections_opened: read(&self.counters.connections_opened),
            matrix_decodes: read(&self.counters.matrix_decodes),
            matrix_reuses: read(&self.counters.matrix_reuses),
            reopened: read(&self.counters.reopened),
        }
    }

    /// Every open repository.
    pub fn list(&self) -> Vec<RepoInfo> {
        self.table()
            .repos
            .values()
            .map(|repo| {
                let state = repo.state();
                RepoInfo {
                    db_path: repo.db_path.clone(),
                    idle: state.idle.len(),
                    out: state.out,
                    matrix_rows: state
                        .matrix
                        .as_ref()
                        .map(|kept| kept.matrix.symbol_ids.len()),
                    allowance: state.allowance,
                }
            })
            .collect()
    }
}

/// Bytes a decoded matrix of `rows` vectors `dim` wide takes: the floats and two id columns.
pub fn matrix_bytes(rows: usize, dim: usize) -> u64 {
    let per_row = dim as u64 * 4 + 16;
    rows as u64 * per_row
}

/// The matrix an index would decode, from its embedding status (0 without vectors).
fn matrix_need(store: &Store) -> u64 {
    match store.embedding_status() {
        Ok(status) if status.model.is_some() => {
            let rows = usize::try_from(status.embedded).unwrap_or(usize::MAX);
            matrix_bytes(rows, status.dim.unwrap_or(0) as usize)
        }
        _ => 0,
    }
}

fn least_recently_used_idle(repos: &HashMap<PathBuf, Arc<Repo>>) -> Option<PathBuf> {
    repos
        .values()
        .filter_map(|repo| {
            let state = repo.state();
            (state.out == 0).then(|| (state.last_used, repo.db_path.clone()))
        })
        .min_by_key(|(last_used, _)| *last_used)
        .map(|(_, path)| path)
}
