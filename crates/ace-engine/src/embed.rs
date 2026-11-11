//! `ace embed`'s engine half: `embed_project`, the `.ace.json` `embedModel` key and the embedder
//! settings the front end builds from the environment. Contract:
//! `plans/rust-port/contracts/embeddings.md` sections 6 and 9.2; oracle `src/engine.ts`
//! (`loadEmbedModelConfig`, `cmdEmbed`) and `src/index-store.ts` (`embedProject`).
//!
//! Signature stubs written by packet M3-0; the behaviour is packet M3-C's.

use crate::indexer::IndexHooks;
use ace_core::envelope::{CliError, ErrorCode};
use ace_embed::Embedder;
use ace_store::Store;
use std::path::{Path, PathBuf};

/// Groups per write transaction and per progress report.
pub const EMBED_STORE_BATCH: usize = 32;

/// Counts `embed` reports (`embedded + reused <= total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EmbedOutcome {
    pub embedded: u64,
    pub reused: u64,
    pub total: u64,
}

/// What the front end reads from the request environment for the loader (section 9.2).
///
/// M3-0 note: the contract lists these values but gives no type; M3-C owns this and may reshape
/// it (the progress interval stays with `StderrHooks`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmbedSettings {
    /// `ACE_EMBEDDER` is exactly `fake`.
    pub fake: bool,
    /// `ACE_EMBED_MODEL`, raw.
    pub env_model: Option<String>,
    /// `model_cache_dir` (section 2.3), already resolved.
    pub cache_dir: PathBuf,
    /// `ACE_THREADS` when set and valid.
    pub threads: Option<usize>,
}

fn unimplemented_error(name: &str) -> CliError {
    CliError::new(
        ErrorCode::Internal,
        format!("unimplemented: embed::{name} (packet M3-C)"),
    )
}

/// `loadEmbedModelConfig` (section 6.2 step 3): the trimmed `embedModel` of `<root>/.ace.json`;
/// `None` when the file is missing, unreadable or not JSON, or the key is absent or `null`; a
/// usage error when the value is not a string or trims to empty.
pub fn load_embed_model_config(root: &Path) -> Result<Option<String>, CliError> {
    let _ = root;
    Err(unimplemented_error("load_embed_model_config"))
}

/// `embedProject` (section 6.4).
pub fn embed_project(
    store: &mut Store,
    embedder: &mut dyn Embedder,
    force: bool,
    hooks: &mut dyn IndexHooks,
) -> Result<EmbedOutcome, CliError> {
    let _ = (store, embedder, force, hooks);
    Err(unimplemented_error("embed_project"))
}
