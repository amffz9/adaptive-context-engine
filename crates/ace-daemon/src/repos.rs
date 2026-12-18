//! Repos: each repository's index kept open, and its expensive data kept in memory within a budget.
//!
//! Per index file: up to [`POOLED`] idle connections (more are opened when every kept one is in
//! use, and closed when they come back), the decoded vector matrix with the generation it was read
//! at, and an allowance out of the core's memory total. The allowance goes, in this order, to the
//! matrix, to [`CACHE_KIB`] of page cache per pooled connection, and to a memory mapping of up to
//! the file's size (step 1.3 measured the mapping as the gain on a large index). What does not fit
//! is not given: no kept matrix, SQLite's default cache, no mapping. A repository is never refused:
//! when the total is short, idle repositories close, least recently used first, and what is still
//! missing is simply not given.
//!
//! Every kept connection has a WAL size limit ([`WAL_LIMIT`]); when the last connection handed out
//! comes back and the WAL is over the limit (readers kept it from being reset), that job's thread
//! runs a truncating checkpoint before the job returns.
//!
//! An open repository holds the index's in-use mark (a shared lock on `<index>-open`), so a
//! deleting command run elsewhere deletes nothing while the core has the index open. A deleting
//! command run in the core first [`Repos::close`]s the repositories it deletes: every connection
//! comes back and is closed, the mark and the matrix are dropped, and the repositories stay
//! closed (a job that needs one waits) until the deletion is done.
//!
//! A repository no job has used for [`IDLE_RELEASE`] (`ACE_DAEMON_REPO_IDLE_MS`) is released by
//! [`Repos::release_idle`], which the daemon's housekeeping calls: its watch, connections, matrix
//! and in-use mark go, so an idle daemon holds no folder open. It is taken out of the table and
//! kept from reopening until all of that is done; the next job opens it anew, and its first
//! refresh walks the tree.

use crate::repos_allowance::{
    Allowance, Share, plan_allowance, plan_evictions, plan_idle_releases,
};
use crate::watcher::{Watch, WatchSettings};
use ace_core::work::{Cancelled, WorkToken};
use ace_store::vectors::{MatrixRead, VectorMatrix};
use ace_store::{ConnectionLimits, Generation, InUseMark, Store, StoreError, StoreResult};
use std::collections::{HashMap, HashSet};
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
/// The WAL size limit of kept connections (64 MiB): what a reset WAL is truncated to, and the size
/// over which the last job on a repository checkpoints it.
pub const WAL_LIMIT: u64 = 64 * 1024 * 1024;
/// Time between two looks while a repository is closed or its connections come back.
const STEP: Duration = Duration::from_millis(20);
/// How long a repository stays open with no job on it (`ACE_DAEMON_REPO_IDLE_MS` when unset).
pub const IDLE_RELEASE: Duration = Duration::from_secs(300);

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
    /// When a connection was last taken or given back.
    last_used: Instant,
    /// The index's in-use mark, held while the repository is open.
    mark: Option<InUseMark>,
    /// Closed by [`Repos::close`], an eviction or an idle release: a job that still has this
    /// entry starts again.
    closed: bool,
}

/// One open repository.
#[derive(Debug)]
struct Repo {
    db_path: PathBuf,
    state: Mutex<RepoState>,
    /// Held while the matrix is read, so concurrent queries decode it once.
    decoding: Mutex<()>,
    /// The watch of the repository's root, started by the first refresh (stage 3).
    watch: Mutex<Option<WatchSlot>>,
}

/// A repository's watch, or the root it could not be started for.
#[derive(Debug)]
struct WatchSlot {
    root: PathBuf,
    watch: Option<Arc<Watch>>,
}

impl Repo {
    fn state(&self) -> MutexGuard<'_, RepoState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn watch_slot(&self) -> MutexGuard<'_, Option<WatchSlot>> {
        self.watch.lock().unwrap_or_else(PoisonError::into_inner)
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
    evictions: AtomicU64,
    idle_releases: AtomicU64,
    wal_checkpoints: AtomicU64,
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
    /// Idle repositories closed to make room for another.
    pub evictions: u64,
    /// Repositories released after [`IDLE_RELEASE`] with no job on them.
    pub idle_releases: u64,
    /// Truncating checkpoints run when a repository's last job ended over the WAL limit.
    pub wal_checkpoints: u64,
}

/// How much of the total the open repositories' allowances take.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryUse {
    /// The total (`ACE_DAEMON_CACHE_MB`), in bytes.
    pub total: u64,
    /// The sum of the open repositories' allowances, in bytes (never over `total`).
    pub allotted: u64,
    /// Open repositories.
    pub open: usize,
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
    /// Index files of repositories being released after their idle time (out of `repos`, not yet
    /// closed): nothing opens them meanwhile, and a deletion waits for them.
    releasing: HashSet<PathBuf>,
}

/// Every open repository.
#[derive(Debug)]
pub struct Repos {
    /// The memory total for matrices, caches and mappings, in bytes.
    total: u64,
    /// Each kept connection's WAL size limit, in bytes.
    wal_limit: u64,
    /// How the host names itself in an index's in-use mark (`ace mcp`).
    role: String,
    table: Mutex<Table>,
    /// Signalled when a closing or an opening ends.
    changed: Condvar,
    counters: Counters,
    watching: WatchSettings,
    /// How long a repository stays open with no job on it.
    idle_release: Duration,
}

/// An open repository's share of the total, for eviction and idle release.
struct OpenShare {
    path: PathBuf,
    share: Share,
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

/// Marks `repo` closed unless a connection of it is handed out (`false`: a job has it). Once
/// closed, no job takes a connection of it: one that found this entry before it left the table
/// sees `closed` and opens anew.
fn detach(repo: &Repo) -> bool {
    detach_when(repo, |_| true)
}

/// [`detach`], but only when `eligible` still holds for the state as it is now: a plan made
/// from an earlier look can be out of date.
fn detach_when(repo: &Repo, eligible: impl FnOnce(&RepoState) -> bool) -> bool {
    let mut state = repo.state();
    if state.out > 0 || !eligible(&state) {
        return false;
    }
    state.closed = true;
    true
}

/// Closes a [`detach`]ed `repo`: its watch, then its kept connections and matrix, then its in-use
/// mark, so nothing of it is open once the mark is gone.
fn shut(repo: &Repo) {
    *repo.watch_slot() = None;
    let mut state = repo.state();
    state.idle.clear();
    state.matrix = None;
    state.mark = None;
}

/// Every open repository's share, for eviction and idle release.
fn open_shares(table: &Table) -> Vec<OpenShare> {
    table
        .repos
        .iter()
        .map(|(path, repo)| {
            let state = repo.state();
            OpenShare {
                path: path.clone(),
                share: Share {
                    used: state.allowance.total(),
                    idle: state.out == 0,
                    last_used: state.last_used,
                },
            }
        })
        .collect()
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
            wal_limit: WAL_LIMIT,
            role: role.to_string(),
            table: Mutex::new(Table::default()),
            changed: Condvar::new(),
            counters: Counters::default(),
            watching: WatchSettings::default(),
            idle_release: IDLE_RELEASE,
        }
    }

    /// These repositories released after `idle` with no job on them instead of
    /// [`IDLE_RELEASE`].
    #[must_use]
    pub fn with_idle_release(mut self, idle: Duration) -> Repos {
        self.idle_release = idle;
        self
    }

    /// These repositories with other watch settings than the default.
    #[must_use]
    pub fn with_watching(mut self, settings: WatchSettings) -> Repos {
        self.watching = settings;
        self
    }

    /// These repositories with another WAL size limit than [`WAL_LIMIT`] (tests use a small one).
    #[must_use]
    pub fn with_wal_limit(mut self, bytes: u64) -> Repos {
        self.wal_limit = bytes;
        self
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
            // A first connection is counted where it is published (`insert`), so no teardown
            // runs between there and here while it is open.
            let counted = fresh.is_some();
            if state.closed {
                // Closed between finding it and here: wait for the deletion, then open anew.
                if counted {
                    state.out = state.out.saturating_sub(1);
                }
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
            if !counted {
                state.out += 1;
            }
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
        let limited = store.set_limits(&ConnectionLimits {
            cache_kib: allowance.cache_kib,
            mmap_bytes: allowance.mmap,
            wal_limit: self.wal_limit,
        });
        if let Err(error) = limited {
            repo.state().out -= 1;
            return Err(error);
        }
        Ok(store)
    }

    /// Takes a connection back: unbinds it from its job, and keeps it when it is idle (no open
    /// transaction), has run no bulk build ([`Store::ran_bulk_build`]) and fewer than [`POOLED`]
    /// are kept; otherwise closes it. When it was the last
    /// one handed out and the WAL is over the limit, it first runs a truncating checkpoint on
    /// this thread (one that does not wait for other processes).
    pub fn checkin(&self, mut store: Store) {
        let Some(repo) = self.table().repos.get(store.path()).cloned() else {
            return;
        };
        let reusable = store.bind(None).is_ok() && store.is_idle() && !store.ran_bulk_build();
        // Still counted as handed out while it checkpoints, so `close` waits for it.
        let last = repo.state().out == 1;
        if last && reusable && store.wal_size() > self.wal_limit {
            // A failure leaves the WAL as it was; the next last job tries again.
            if store.checkpoint_now().is_ok() {
                self.counters
                    .wal_checkpoints
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        let mut state = repo.state();
        // Idle time counts from the end of the last use.
        state.last_used = Instant::now();
        if reusable && !state.closed && state.idle.len() < POOLED {
            state.out = state.out.saturating_sub(1);
            state.idle.push(store);
            return;
        }
        // Closed before it stops counting as handed out: `close` must not see the repository
        // free while this file is still open (Windows then refuses the deletion that follows).
        drop(state);
        drop(store);
        let mut state = repo.state();
        state.out = state.out.saturating_sub(1);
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
            while table.closing.contains_key(db_path) || table.releasing.contains(db_path) {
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
            repo.state().out += 1;
            return (repo, Some(store));
        }
        let need = matrix_need(&store);
        let file_size = std::fs::metadata(db_path).map_or(0, |m| m.len());
        let wanted = plan_allowance(cap.unwrap_or(u64::MAX), need, file_size).total();
        self.evict_for(&mut table, wanted);
        let free = self.free(&table.repos);
        let allowance = plan_allowance(free.min(cap.unwrap_or(u64::MAX)), need, file_size);
        let repo = Arc::new(Repo {
            db_path: db_path.to_path_buf(),
            state: Mutex::new(RepoState {
                idle: Vec::new(),
                // The first connection, counted before any teardown can see the entry.
                out: 1,
                matrix: None,
                allowance,
                cap,
                identity: identity(db_path),
                last_used: Instant::now(),
                mark,
                closed: false,
            }),
            decoding: Mutex::new(()),
            watch: Mutex::new(None),
        });
        table.repos.insert(db_path.to_path_buf(), Arc::clone(&repo));
        self.counters.repos_opened.fetch_add(1, Ordering::Relaxed);
        (repo, Some(store))
    }

    /// Closes the repositories of `indexes` for a deletion: no job opens them again until the
    /// returned [`Closed`] is dropped; once every connection handed out has come back (the caller
    /// has cancelled the jobs using them), all are closed and the in-use marks and matrices
    /// dropped. A repository being released for idleness is waited for first. Waiting ticks
    /// `token`; `Err` when it is cancelled (nothing stays closed).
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
            .any(|index| table.opening.contains_key(index) || table.releasing.contains(index))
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
            while !detach(repo) {
                step(token)?;
                std::thread::sleep(STEP);
            }
            shut(repo);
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

    /// Closes idle repositories, least recently used first, until `wanted` bytes (or the whole
    /// total) are free. One that a job took meanwhile stays open.
    fn evict_for(&self, table: &mut Table, wanted: u64) {
        let open = open_shares(table);
        let shares: Vec<Share> = open.iter().map(|open| open.share).collect();
        for victim in plan_evictions(self.total, wanted, &shares) {
            let path = &open[victim].path;
            let Some(repo) = table.repos.get(path).cloned() else {
                continue;
            };
            if !detach(&repo) {
                continue;
            }
            shut(&repo);
            table.repos.remove(path);
            self.counters.evictions.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Releases every repository idle for the idle-release time at `now` (see
    /// [`plan_idle_releases`]) whose index no job in `busy` uses and that no job is opening or
    /// closing. Each is taken out of the table and kept from reopening (a job that needs it waits,
    /// as for a deletion) until its watch, connections and matrix are closed and its in-use mark
    /// dropped, in that order. Returns how many were released.
    pub fn release_idle(&self, now: Instant, busy: &[PathBuf]) -> usize {
        let released = self.detach_idle(now, busy);
        self.finish_release(&released);
        released.len()
    }

    /// The second half of [`Repos::release_idle`], outside the table lock: closes the detached
    /// repositories, then lets jobs open them again.
    fn finish_release(&self, released: &[Arc<Repo>]) {
        for repo in released {
            shut(repo);
        }
        let mut table = self.table();
        for repo in released {
            table.releasing.remove(&repo.db_path);
        }
        drop(table);
        self.changed.notify_all();
        self.counters
            .idle_releases
            .fetch_add(released.len() as u64, Ordering::Relaxed);
    }

    /// The first half of [`Repos::release_idle`], under the table lock: the idle repositories
    /// marked closed, out of the table and in `releasing`.
    fn detach_idle(&self, now: Instant, busy: &[PathBuf]) -> Vec<Arc<Repo>> {
        let mut table = self.table();
        let open = open_shares(&table);
        let shares: Vec<Share> = open.iter().map(|open| open.share).collect();
        let mut detached = Vec::new();
        for victim in plan_idle_releases(now, self.idle_release, &shares) {
            let path = &open[victim].path;
            if busy.contains(path)
                || table.opening.contains_key(path)
                || table.closing.contains_key(path)
            {
                continue;
            }
            let Some(repo) = table.repos.get(path).cloned() else {
                continue;
            };
            // A job may have used it since the plan was made.
            let idle_time = self.idle_release;
            if !detach_when(&repo, |state| {
                now.saturating_duration_since(state.last_used) >= idle_time
            }) {
                continue;
            }
            table.repos.remove(path);
            table.releasing.insert(path.clone());
            detached.push(repo);
        }
        detached
    }

    /// The watch of `root`, whose open index file is `db_path`; `None` when there is none (see
    /// [`Repos::walked`]).
    pub fn watch(&self, db_path: &Path, root: &Path) -> Option<Arc<Watch>> {
        let repo = self.table().repos.get(db_path).cloned()?;
        let slot = repo.watch_slot();
        slot.as_ref()
            .filter(|kept| kept.root == root)
            .and_then(|kept| kept.watch.clone())
    }

    /// A refresh without a watch walked `root` and found `files` candidates: a repository large
    /// enough for the watcher to vouch for gets a watch (once; the next walk is its first).
    pub fn walked(&self, db_path: &Path, root: &Path, files: usize) {
        if !self.watching.enabled || files < self.watching.min_files {
            return;
        }
        let Some(repo) = self.table().repos.get(db_path).cloned() else {
            return;
        };
        let mut slot = repo.watch_slot();
        if slot.as_ref().is_some_and(|kept| kept.root == root) {
            return;
        }
        *slot = Some(WatchSlot {
            root: root.to_path_buf(),
            watch: Watch::start(root, db_path, self.watching)
                .ok()
                .map(Arc::new),
        });
    }

    /// A command wrote the index `db_path` outside a refresh: its watch stops vouching until a
    /// refresh has walked.
    pub fn wrote_outside(&self, db_path: &Path) {
        let Some(repo) = self.table().repos.get(db_path).cloned() else {
            return;
        };
        if let Some(watch) = repo
            .watch_slot()
            .as_ref()
            .and_then(|slot| slot.watch.as_ref())
        {
            watch.wrote_outside();
        }
    }

    /// What the total leaves after every open repository's allowance.
    fn free(&self, repos: &HashMap<PathBuf, Arc<Repo>>) -> u64 {
        self.total.saturating_sub(allotted(repos))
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
        // The table stays locked until the allowance is replaced, so no repository is opened
        // against the old one (the sum of allowances never exceeds the total).
        let table = self.table();
        let others: u64 = table
            .repos
            .values()
            .filter(|other| !std::ptr::eq(other.as_ref(), repo))
            .map(|other| other.state().allowance.total())
            .sum();
        let mut state = repo.state();
        if state.closed {
            return;
        }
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
            evictions: read(&self.counters.evictions),
            idle_releases: read(&self.counters.idle_releases),
            wal_checkpoints: read(&self.counters.wal_checkpoints),
        }
    }

    /// The total and what the open repositories' allowances take of it.
    pub fn memory(&self) -> MemoryUse {
        let table = self.table();
        MemoryUse {
            total: self.total,
            allotted: allotted(&table.repos),
            open: table.repos.len(),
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

/// The sum of `repos`' allowances.
fn allotted(repos: &HashMap<PathBuf, Arc<Repo>>) -> u64 {
    repos
        .values()
        .map(|repo| repo.state().allowance.total())
        .sum()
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

#[cfg(test)]
mod tests;
