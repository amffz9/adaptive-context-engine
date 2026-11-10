//! Root resolution and index location. Packet P5.
//! Contract: `plans/rust-port/contracts/discovery-location.md`.

use ace_core::envelope::CliError;
use std::path::{Path, PathBuf};

/// The environment the resolution reads, passed in so tests need no process state.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub ace_root: Option<String>,
    pub ace_index_dir: Option<String>,
    pub xdg_cache_home: Option<String>,
    pub home: Option<String>,
    /// True when any `GIT_*` variable is set.
    pub any_git_var: bool,
}

/// Where the index lives for one root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexLocation {
    pub root: PathBuf,
    pub db_path: PathBuf,
    /// `true` for `<root>/.ace.db`.
    pub repo_local: bool,
}

/// `--root`, then `ACE_ROOT`, then the Git work tree, then `cwd`; returns the canonical root.
/// Usage errors carry the oracle's messages (`--root does not exist: <abs>` ...).
pub fn resolve_root(cwd: &Path, env: &Env, root_arg: Option<&str>) -> Result<PathBuf, CliError> {
    let _ = (cwd, env, root_arg);
    unimplemented!("packet P5")
}

/// Computes the index file for `root` (and, outside repo-local mode, creates its directory and keeps
/// `root.json`).
pub fn locate_index(root: &Path, cwd: &Path, env: &Env) -> Result<IndexLocation, CliError> {
    let _ = (root, cwd, env);
    unimplemented!("packet P5")
}
