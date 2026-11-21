//! The seam between a command and the process it runs in.
//!
//! One-shot ([`OneShotIndex`]) resolves the root, opens a new connection and decodes the vector
//! matrix every time, which is what a process that exits after one command wants. A long-lived
//! host (the server core in `ace mcp`) implements [`IndexHost`] to hand out kept connections, keep
//! the decoded matrix while the index's vector generation is unchanged and remember resolved
//! roots. Commands run the same code either way.

use crate::indexer::{self, IndexHooks, IndexOptions, IndexSummary};
use crate::location::{self, Env};
use ace_core::envelope::CliError;
use ace_store::vectors::VectorMatrix;
use ace_store::{Store, StoreResult};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where a command's root, index connection and vector matrix come from.
pub trait IndexHost: Send + Sync + std::fmt::Debug {
    /// `--root`, then `ACE_ROOT`, then the Git work tree, then `cwd` (see
    /// [`location::resolve_root`]); a host may answer from memory while the answer still holds.
    fn resolve_root(
        &self,
        cwd: &Path,
        env: &Env,
        root_arg: Option<&str>,
    ) -> Result<PathBuf, CliError> {
        location::resolve_root(cwd, env, root_arg)
    }

    /// A connection to the index file `db_path` of `root`, opened through [`Store::open`] or kept
    /// from an earlier command.
    fn checkout(&self, root: &Path, db_path: &Path) -> StoreResult<Store>;

    /// The command is done with `store`. Default: close it.
    fn checkin(&self, store: Store) {
        drop(store);
    }

    /// Every linked vector of the current model (`None` when there are none), decoded from
    /// `store` or kept while the index's vector generation is unchanged.
    fn vector_matrix(&self, store: &Store) -> StoreResult<Option<Arc<VectorMatrix>>>;

    /// Brings the index of `root` (`store` is its connection) up to date. Default: the full walk
    /// ([`indexer::index_project_with`]); a host that watches the root may look only at what
    /// changed ([`indexer::refresh_index`]).
    fn refresh(
        &self,
        root: &Path,
        store: &mut Store,
        hooks: &mut dyn IndexHooks,
        options: &IndexOptions,
    ) -> Result<IndexSummary, CliError> {
        indexer::index_project_with(root, store, hooks, options)
    }

    /// A command wrote the index outside a refresh (`inspect` of one file indexes it even when a
    /// walk would not list it), so the next refresh must walk. Default: nothing.
    fn wrote_outside_refresh(&self, _store: &Store) {}

    /// A deleting command (`cache clear`, `cache prune`, `uninit`) is about to delete the indexes
    /// `db_paths`. A host closes what it keeps open there first: it cancels the lookups using
    /// them and refuses ([`ace_core::envelope::ErrorCode::InUse`]) while a long command runs on
    /// one, unless `force`, which cancels it. They stay closed until the returned value is
    /// dropped. One-shot holds nothing (the default).
    fn release(&self, _db_paths: &[PathBuf], _force: bool) -> Result<Released, CliError> {
        Ok(Box::new(()))
    }
}

/// Keeps released indexes closed in their host while it lives.
pub type Released = Box<dyn std::any::Any>;

/// One-shot: a new connection per command, the matrix decoded per query.
#[derive(Debug, Clone, Copy, Default)]
pub struct OneShotIndex;

impl IndexHost for OneShotIndex {
    fn checkout(&self, _root: &Path, db_path: &Path) -> StoreResult<Store> {
        Store::open(db_path)
    }

    fn vector_matrix(&self, store: &Store) -> StoreResult<Option<Arc<VectorMatrix>>> {
        Ok(store.load_vector_matrix()?.map(Arc::new))
    }
}

/// A root resolved for one request: the working directory, environment and `--root` it was
/// resolved from, and the canonical root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRoot {
    pub cwd: PathBuf,
    pub env: Env,
    pub root_arg: Option<String>,
    pub root: PathBuf,
}

/// [`OneShotIndex`] for a command whose caller already resolved its root (a client does, to
/// decide where the command goes): the root of that same request is not resolved again.
#[derive(Debug, Clone)]
pub struct OneShotWithRoot(pub ResolvedRoot);

impl IndexHost for OneShotWithRoot {
    fn resolve_root(
        &self,
        cwd: &Path,
        env: &Env,
        root_arg: Option<&str>,
    ) -> Result<PathBuf, CliError> {
        let known = &self.0;
        if known.cwd == cwd && known.env == *env && known.root_arg.as_deref() == root_arg {
            return Ok(known.root.clone());
        }
        location::resolve_root(cwd, env, root_arg)
    }

    fn checkout(&self, root: &Path, db_path: &Path) -> StoreResult<Store> {
        OneShotIndex.checkout(root, db_path)
    }

    fn vector_matrix(&self, store: &Store) -> StoreResult<Option<Arc<VectorMatrix>>> {
        OneShotIndex.vector_matrix(store)
    }
}
