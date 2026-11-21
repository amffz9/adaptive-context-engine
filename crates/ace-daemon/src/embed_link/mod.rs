//! EmbedLink: how a core's jobs get embeddings, from a [`SessionPool`] in the core's own process
//! (tests) or from the embedding worker, a child process the host starts and reaches over the
//! pipes it inherits (`ace daemon worker`).
//!
//! - [`wire`]: the frames on those pipes.
//! - [`host`]: the host's end: starting the worker, carrying every job's calls, the idle rule,
//!   starting it again after it has gone, the job's loader.
//! - [`worker`]: the worker's end: the pool served over its standard input and output, each call
//!   with a token of its own, and the worker's own exit rules.
//! - [`process`]: the production worker process.

pub mod host;
pub mod process;
pub mod wire;
pub mod worker;

#[cfg(test)]
mod tests;

use crate::jobs::Job;
use crate::session_pool::{PooledLoader, SessionPool};
use ace_embed::{EmbedError, Embedder, EmbedderLoader, LoadRequest};
use host::{LinkedLoader, WorkerLink};
use std::path::Path;
use std::sync::Arc;

/// Where a core's sessions live.
#[derive(Debug, Clone)]
pub(crate) enum EmbedLink {
    /// In the core's own process (tests).
    InProcess(Arc<SessionPool>),
    /// In the embedding worker.
    Worker(Arc<WorkerLink>),
}

impl EmbedLink {
    /// The loader of `job`'s command.
    pub(crate) fn loader(&self, job: &Arc<Job>) -> JobLoader {
        match self {
            EmbedLink::InProcess(pool) => {
                JobLoader::Pooled(PooledLoader::new(Arc::clone(pool), Arc::clone(job)))
            }
            EmbedLink::Worker(link) => {
                JobLoader::Linked(LinkedLoader::new(Arc::clone(link), Arc::clone(job)))
            }
        }
    }

    /// Drops the idle sessions whose model files are under `directory` (it is being deleted).
    pub(crate) fn forget_under(&self, directory: &Path) {
        match self {
            EmbedLink::InProcess(pool) => pool.forget_under(directory),
            EmbedLink::Worker(link) => link.forget_under(directory),
        }
    }

    /// Models loaded for this core.
    pub(crate) fn loads(&self) -> u64 {
        match self {
            EmbedLink::InProcess(pool) => pool.loads(),
            EmbedLink::Worker(link) => link.loads(),
        }
    }
}

/// A job's loader.
#[derive(Debug)]
pub enum JobLoader {
    Pooled(PooledLoader),
    Linked(LinkedLoader),
}

impl EmbedderLoader for JobLoader {
    fn load(&self, request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
        match self {
            JobLoader::Pooled(loader) => loader.load(request),
            JobLoader::Linked(loader) => loader.load(request),
        }
    }
}
