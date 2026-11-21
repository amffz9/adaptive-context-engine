//! Repos: each repository's index kept open, and its expensive data kept in memory within a budget.
//!
//! Per index file: up to [`POOLED`] idle connections (more are opened when every kept one is in
//! use, and closed when they come back), the decoded vector matrix with the generation it was read
//! at, and an allowance out of the core's memory total. The allowance goes, in this order, to the
//! matrix, to [`CACHE_KIB`] of page cache per pooled connection, and to a memory mapping of up to
//! the file's size (step 1.3 measured the mapping as the gain on a large index). What does not fit
//! is not given: no kept matrix, SQLite's default cache, no mapping. A repository is never refused.

use crate::repos_allowance::{Allowance, plan_allowance};
use ace_store::vectors::{MatrixRead, VectorMatrix};
use ace_store::{Generation, Store, StoreResult};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// Idle connections kept per repository.
pub const POOLED: usize = 4;
/// Page cache per pooled connection, in KiB (8 MiB).
pub const CACHE_KIB: u64 = 8 * 1024;
/// SQLite's default page cache (`-2000`), used when the allowance has no room for [`CACHE_KIB`].
pub const DEFAULT_CACHE_KIB: u64 = 2000;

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

/// Every open repository.
#[derive(Debug)]
pub struct Repos {
    /// The memory total for matrices, caches and mappings, in bytes.
    total: u64,
    repos: Mutex<HashMap<PathBuf, Arc<Repo>>>,
    counters: Counters,
}

impl Repos {
    /// Repositories sharing `total` bytes (`ACE_DAEMON_CACHE_MB`).
    pub fn new(total: u64) -> Repos {
        Repos {
            total,
            repos: Mutex::new(HashMap::new()),
            counters: Counters::default(),
        }
    }

    fn repos(&self) -> MutexGuard<'_, HashMap<PathBuf, Arc<Repo>>> {
        self.repos.lock().unwrap_or_else(PoisonError::into_inner)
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
    /// store's normal open. `cap` is the repository's own limit in bytes.
    pub fn checkout(&self, db_path: &Path, cap: Option<u64>) -> StoreResult<Store> {
        let (repo, fresh) = self.repo(db_path, cap)?;
        let mut state = repo.state();
        state.last_used = Instant::now();
        let mut store = fresh;
        if store.is_none() {
            while let Some(kept) = state.idle.pop() {
                if kept.schema_current().unwrap_or(false) && identity(db_path) == state.identity {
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
        let Some(repo) = self.repos().get(store.path()).cloned() else {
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
    /// is not open: its allowance is planned from what the total leaves after the other
    /// repositories, closing idle ones least recently used first when that is not enough.
    fn repo(&self, db_path: &Path, cap: Option<u64>) -> StoreResult<(Arc<Repo>, Option<Store>)> {
        if let Some(repo) = self.repos().get(db_path).cloned() {
            return Ok((repo, None));
        }
        let store = self.open_store(db_path)?;
        let need = matrix_need(&store);
        let file_size = std::fs::metadata(db_path).map_or(0, |m| m.len());
        let mut repos = self.repos();
        if let Some(repo) = repos.get(db_path).cloned() {
            // Opened meanwhile by another job: use this connection as a temporary one.
            return Ok((repo, Some(store)));
        }
        let wanted = plan_allowance(cap.unwrap_or(u64::MAX), need, file_size).total();
        let mut free = self.free(&repos);
        while free < wanted.min(self.total) {
            let Some(victim) = least_recently_used_idle(&repos) else {
                break;
            };
            repos.remove(&victim);
            free = self.free(&repos);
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
            }),
            decoding: Mutex::new(()),
        });
        repos.insert(db_path.to_path_buf(), Arc::clone(&repo));
        self.counters.repos_opened.fetch_add(1, Ordering::Relaxed);
        Ok((repo, Some(store)))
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
        let Some(repo) = self.repos().get(store.path()).cloned() else {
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
            let repos = self.repos();
            repos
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
        self.repos()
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
