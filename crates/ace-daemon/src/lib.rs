//! The server core: runs commands as jobs in one long-lived process, keeping what is expensive to
//! start between them.
//!
//! - [`jobs`]: every job, its state and ticks, cancelling, the watchdog.
//! - [`repos`]: per repository, kept index connections (memory-mapped within an allowance) and
//!   the decoded vector matrix kept while its generation is unchanged.
//! - [`writer_gate`]: the order of this core's writers in front of each index's writer lock.
//! - [`session_pool`]: loaded embedders.
//! - [`runner`]: one command as a job, through the front end's own parse-and-execute body.
//! - [`roots`]: resolved roots remembered while they hold.
//!
//! Stage 1 hosts the core inside `ace mcp`; stage 2 moves it into a daemon.

#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod jobs;
pub mod repos;
mod repos_allowance;
pub mod roots;
pub mod runner;
pub mod session_pool;
pub mod writer_gate;

pub use jobs::{Busy, Job, JobId, JobInfo, JobKind, JobState, Timing, WaitsFor};
pub use repos::ReposStats;
pub use repos_allowance::Allowance;
pub use runner::{Execute, JobHooks, JobParts, Outcome, Request, StderrListener};

use ace_engine::commands::EnvVars;
use runner::Runner;
use std::sync::Arc;

/// Jobs running at once before a request is refused as busy.
pub const MAX_JOBS: usize = 16;
/// `ACE_DAEMON_CACHE_MB` when unset.
pub const DEFAULT_CACHE_MB: u64 = 1024;

/// How a core is set up; read once when it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreSettings {
    /// The memory total for kept matrices, page caches and mappings (`ACE_DAEMON_CACHE_MB`).
    pub cache_bytes: u64,
    pub max_jobs: usize,
    pub timing: Timing,
}

impl Default for CoreSettings {
    fn default() -> Self {
        CoreSettings {
            cache_bytes: DEFAULT_CACHE_MB * 1024 * 1024,
            max_jobs: MAX_JOBS,
            timing: Timing::default(),
        }
    }
}

impl CoreSettings {
    /// `ACE_DAEMON_CACHE_MB` (a whole number of MiB; `0` keeps nothing extra) from the host's
    /// environment; anything unreadable is the default.
    pub fn from_vars(vars: &EnvVars) -> CoreSettings {
        let cache_mb = vars
            .get("ACE_DAEMON_CACHE_MB")
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_CACHE_MB);
        CoreSettings {
            cache_bytes: cache_mb.saturating_mul(1024 * 1024),
            ..CoreSettings::default()
        }
    }
}

/// What a core has done, for `ACE_DAEMON_TRACE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreReport {
    /// `(kind, final state, count)`.
    pub served: Vec<(JobKind, &'static str, u64)>,
    pub model_loads: u64,
    pub repos: ReposStats,
    /// Roots `(answered from memory, resolved afresh)`.
    pub roots: (u64, u64),
}

impl std::fmt::Display for CoreReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let served: Vec<String> = self
            .served
            .iter()
            .map(|(kind, state, count)| format!("{} {state} {count}", kind.as_str()))
            .collect();
        write!(
            f,
            "[ace] core: jobs served: {}; model loads: {}; repositories opened: {}; \
             connections opened: {}; matrix decodes: {}, reused: {}; roots from memory: {}, \
             resolved: {}",
            if served.is_empty() {
                "none".to_string()
            } else {
                served.join(", ")
            },
            self.model_loads,
            self.repos.repos_opened,
            self.repos.connections_opened,
            self.repos.matrix_decodes,
            self.repos.matrix_reuses,
            self.roots.0,
            self.roots.1,
        )
    }
}

/// The server core.
pub struct Core {
    jobs: jobs::Jobs,
    runner: Runner,
    execute: Arc<Execute>,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("jobs", &self.jobs)
            .finish_non_exhaustive()
    }
}

impl Core {
    /// A core that runs commands through `execute`. Nothing is opened or loaded until a job
    /// needs it.
    pub fn new(settings: CoreSettings, execute: Arc<Execute>) -> Core {
        Core {
            jobs: jobs::Jobs::new(settings.max_jobs, settings.timing),
            runner: Runner {
                repos: Arc::new(repos::Repos::new(settings.cache_bytes)),
                gate: Arc::new(writer_gate::WriterGate::default()),
                sessions: Arc::new(session_pool::SessionPool::default()),
                roots: Arc::new(roots::RootMemo::default()),
            },
            execute,
        }
    }

    /// Registers a job for `argv`; `Busy` when [`CoreSettings::max_jobs`] are running.
    pub fn register(&self, argv: &[String]) -> Result<Arc<Job>, Busy> {
        self.jobs.register(argv)
    }

    /// Runs `request` as `job` (registered for it) on this thread and ends the job.
    pub fn run(&self, job: &Arc<Job>, request: &Request) -> Outcome {
        let (outcome, panicked) = self.runner.run(job, request, self.execute.as_ref());
        let state = if job.token.is_cancelled() {
            JobState::Cancelled
        } else if panicked || outcome.code == 1 {
            JobState::Failed
        } else {
            JobState::Done
        };
        self.jobs.finish(job, state);
        outcome
    }

    /// Registers and runs `request` on this thread.
    pub fn execute(&self, request: &Request) -> Result<Outcome, Busy> {
        let job = self.register(&request.argv)?;
        Ok(self.run(&job, request))
    }

    /// Cancels a running job. `false` when it is not running.
    pub fn cancel(&self, id: JobId) -> bool {
        self.jobs.cancel(id)
    }

    /// Cancels every running job.
    pub fn cancel_all(&self) {
        self.jobs.cancel_all();
    }

    /// Running jobs, and the recently finished ones when `all`.
    pub fn jobs(&self, all: bool) -> Vec<JobInfo> {
        self.jobs.list(all)
    }

    pub fn job(&self, id: JobId) -> Option<Arc<Job>> {
        self.jobs.get(id)
    }

    /// Open repositories.
    pub fn repos(&self) -> Vec<repos::RepoInfo> {
        self.runner.repos.list()
    }

    pub fn report(&self) -> CoreReport {
        CoreReport {
            served: self.jobs.served(),
            model_loads: self.runner.sessions.loads(),
            repos: self.runner.repos.stats(),
            roots: self.runner.roots.counts(),
        }
    }
}
