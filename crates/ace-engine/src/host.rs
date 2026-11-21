//! The seam between a command and the process it runs in.
//!
//! One-shot ([`OneShotIndex`]) resolves the root, opens a new connection and decodes the vector
//! matrix every time, which is what a process that exits after one command wants. A long-lived
//! host (the server core in `ace mcp`) implements [`IndexHost`] to hand out kept connections, keep
//! the decoded matrix while the index's vector generation is unchanged and remember resolved
//! roots. Commands run the same code either way.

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
}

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
