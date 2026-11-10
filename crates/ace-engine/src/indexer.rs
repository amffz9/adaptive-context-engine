//! Keeps the store equal to the tree. Packet P9.
//! Contract: `plans/rust-port/contracts/indexer-commands.md`.

use ace_core::envelope::CliError;
use ace_store::Store;
use std::path::Path;

/// What one `index_project` run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSummary {
    pub indexed: usize,
    pub cached: usize,
    pub skipped: usize,
    pub removed: usize,
    pub elapsed_ms: u64,
}

/// Progress and notices go through this, so the front end decides what reaches stderr.
pub trait IndexHooks {
    fn progress(&mut self, done: usize, total: usize);
    fn writer_wait(&mut self);
}

/// Brings the index for `root` up to date.
pub fn index_project(
    root: &Path,
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
) -> Result<IndexSummary, CliError> {
    let _ = (root, store, hooks);
    unimplemented!("packet P9")
}

/// Indexes exactly one file (the `inspect` path): stat, read, stat again, retry up to 3 times.
pub fn validate_file(root: &Path, store: &mut Store, file: &Path) -> Result<(), CliError> {
    let _ = (root, store, file);
    unimplemented!("packet P9")
}
