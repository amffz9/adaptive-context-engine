//! The server core: runs commands as jobs in one long-lived process, keeping what is expensive to
//! start between them.
//!
//! - [`jobs`]: every job, its state, ticks and clients, joining and refusing long commands,
//!   cancelling, the watchdog.
//! - [`repos`]: per repository, kept index connections (memory-mapped within an allowance), the
//!   decoded vector matrix kept while its generation is unchanged, and the in-use mark.
//! - [`turns`]: the order of this core's writers in front of each index's writer lock, and the
//!   bulk-build slots.
//! - [`session_pool`]: loaded embedders.
//! - [`embed_link`]: how jobs get embeddings: from the embedding worker, a child process on
//!   inherited pipes that holds the sessions (or, in tests, from a pool in the core's process).
//! - [`runner`]: one command as a job, through the front end's own parse-and-execute body.
//! - [`roots`]: resolved roots remembered while they hold.
//! - [`adapter`]: what every adapter does with a request (`ace mcp`'s and the socket's).
//! - [`watcher`] (stage 3): which files changed since a repository's last refresh, when that can
//!   be proved, so the refresh need not walk the tree.
//!
//! The daemon (stage 2), which hosts a core behind a local socket:
//!
//! - [`endpoint`]: the daemon directory, its files, the build id and the endpoint key.
//! - [`transport`]: connecting, listening, frames with deadlines, outboxes ([`frame`] is the
//!   framing it shares with the worker's pipes, [`protocol`] the messages).
//! - [`serve`]: the socket adapter onto the core.
//! - [`lifecycle`]: a daemon's claim, housekeeping and exit.
//! - [`launcher`]: starting a daemon through a trampoline, from a copy of the executable, with
//!   the start marker and its back-off.
//! - [`control`]: `ace daemon status`, `stop`, `jobs`, `cancel`.
//! - [`remote`]: the client side: a command sent to the daemon and followed, or a miss.
//!
//! Stage 1 hosts the core inside `ace mcp`; stage 2 also hosts it in a daemon.

#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod adapter;
pub mod control;
#[cfg(windows)]
mod creation_flags;
pub mod embed_link;
pub mod endpoint;
pub mod frame;
pub mod jobs;
pub mod launcher;
pub mod lifecycle;
pub mod protocol;
pub mod remote;
pub mod repos;
mod repos_allowance;
pub mod roots;
pub mod runner;
pub mod serve;
pub mod session_pool;
#[cfg(test)]
mod test_support;
pub mod transport;
pub mod turns;
pub mod watcher;

pub use embed_link::host::{LinkEvent, LinkTiming, OnLinkEvent, SpawnWorker, WorkerLink};
pub use jobs::{
    Busy, ClientId, Job, JobId, JobInfo, JobKind, JobLine, JobState, LongKey, Progress,
    Registration, Ticket, Timing, WaitsFor,
};
pub use repos::{MemoryUse, ReposStats};
pub use repos_allowance::Allowance;
pub use runner::{FrontEnd, JobHooks, JobParts, LongCommand, Outcome, Request, StderrListener};
pub use session_pool::Load;

use ace_engine::commands::EnvVars;
use ace_engine::location::Env;
use embed_link::EmbedLink;
use runner::Runner;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    /// When an idle embedding worker is closed.
    pub worker: LinkTiming,
    /// How the host names itself in the in-use marks of the indexes it keeps open
    /// ([`MCP_ROLE`] or [`DAEMON_ROLE`]).
    pub role: &'static str,
    /// How repositories are watched (stage 3).
    pub watch: watcher::WatchSettings,
    /// How long a repository stays open with no job on it, when the host releases idle ones
    /// (`ACE_DAEMON_REPO_IDLE_MS`).
    pub repo_idle: Duration,
}

impl Default for CoreSettings {
    fn default() -> Self {
        CoreSettings {
            cache_bytes: DEFAULT_CACHE_MB * 1024 * 1024,
            max_jobs: MAX_JOBS,
            timing: Timing::default(),
            worker: LinkTiming::default(),
            role: MCP_ROLE,
            watch: watcher::WatchSettings::default(),
            repo_idle: repos::IDLE_RELEASE,
        }
    }
}

impl CoreSettings {
    /// From the host's environment: `ACE_DAEMON_CACHE_MB` (a whole number of MiB; `0` keeps
    /// nothing extra), `ACE_DAEMON_IDLE_MS` and `ACE_DAEMON_GPU_IDLE_MS` for the embedding
    /// worker, `ACE_DAEMON_REPO_IDLE_MS` for releasing idle repositories, and
    /// `ACE_DAEMON_WATCH=0` to refresh by walking (no watcher); anything unreadable is the
    /// default.
    pub fn from_vars(vars: &EnvVars) -> CoreSettings {
        let number = |name: &str| {
            vars.get(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        let defaults = CoreSettings::default();
        CoreSettings {
            cache_bytes: number("ACE_DAEMON_CACHE_MB")
                .unwrap_or(DEFAULT_CACHE_MB)
                .saturating_mul(1024 * 1024),
            worker: LinkTiming {
                idle: number("ACE_DAEMON_IDLE_MS")
                    .map_or(defaults.worker.idle, Duration::from_millis),
                gpu_idle: number("ACE_DAEMON_GPU_IDLE_MS")
                    .map_or(defaults.worker.gpu_idle, Duration::from_millis),
            },
            watch: watcher::WatchSettings {
                enabled: vars.get("ACE_DAEMON_WATCH").map(|value| value.trim()) != Some("0"),
                ..defaults.watch
            },
            repo_idle: number("ACE_DAEMON_REPO_IDLE_MS")
                .map_or(defaults.repo_idle, Duration::from_millis),
            ..defaults
        }
    }
}

/// What a core has done, for `ACE_DAEMON_TRACE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreReport {
    /// `(kind, final state, count)`.
    pub served: Vec<(JobKind, &'static str, u64)>,
    /// Queries done in hybrid mode with a vector from the embedding worker.
    pub hybrid: u64,
    pub model_loads: u64,
    pub repos: ReposStats,
    /// The memory total and what open repositories take of it.
    pub memory: MemoryUse,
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
            "[ace] core: jobs served: {}; hybrid answers: {}; model loads: {}; repositories opened: {}; \
             connections opened: {}; matrix decodes: {}, reused: {}; evicted: {}; \
             released idle: {}; WAL checkpoints: {}; open now: {}, allotted {} of {} MiB; \
             roots from memory: {}, resolved: {}",
            if served.is_empty() {
                "none".to_string()
            } else {
                served.join(", ")
            },
            self.hybrid,
            self.model_loads,
            self.repos.repos_opened,
            self.repos.connections_opened,
            self.repos.matrix_decodes,
            self.repos.matrix_reuses,
            self.repos.evictions,
            self.repos.idle_releases,
            self.repos.wal_checkpoints,
            self.memory.open,
            self.memory.allotted.div_ceil(1024 * 1024),
            self.memory.total / (1024 * 1024),
            self.roots.0,
            self.roots.1,
        )
    }
}

/// The server core.
pub struct Core {
    jobs: Arc<jobs::Jobs>,
    runner: Runner,
    front: Arc<dyn FrontEnd>,
    settings: CoreSettings,
}

impl std::fmt::Debug for Core {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Core")
            .field("jobs", &self.jobs)
            .finish_non_exhaustive()
    }
}

/// The in-use mark of a core hosted by `ace mcp`.
pub const MCP_ROLE: &str = "ace mcp";
/// The in-use mark of a core hosted by the daemon.
pub const DAEMON_ROLE: &str = "ace daemon";

impl Core {
    /// A core that runs commands through `front`. Nothing is opened or loaded until a job
    /// needs it. Its sessions are in its own process until [`Core::with_worker`].
    pub fn new(settings: CoreSettings, front: Arc<dyn FrontEnd>) -> Core {
        let jobs = Arc::new(jobs::Jobs::new(settings.max_jobs, settings.timing));
        Core {
            runner: Runner {
                jobs: Arc::clone(&jobs),
                repos: Arc::new(
                    repos::Repos::new(settings.cache_bytes, settings.role)
                        .with_watching(settings.watch)
                        .with_idle_release(settings.repo_idle),
                ),
                gate: Arc::new(turns::WriterGate::default()),
                bulk: Arc::new(turns::BulkSlots::default()),
                embed: EmbedLink::InProcess(Arc::new(session_pool::SessionPool::default())),
                roots: Arc::new(roots::RootMemo::default()),
            },
            jobs,
            front,
            settings,
        }
    }

    /// This core with its sessions in-process, loaded through `load` instead of
    /// `ace_embed::load` (a test's own embedder).
    #[must_use]
    pub fn with_loader(mut self, load: Arc<Load>) -> Core {
        self.runner.embed =
            EmbedLink::InProcess(Arc::new(session_pool::SessionPool::with_load(load)));
        self
    }

    /// This core with its sessions in an embedding worker that `spawner` starts when a job first
    /// needs a model (and again after it has gone); `on_event` hears it start and end.
    #[must_use]
    pub fn with_worker(
        mut self,
        spawner: Arc<dyn SpawnWorker>,
        on_event: Option<Arc<OnLinkEvent>>,
    ) -> Core {
        self.runner.embed = EmbedLink::Worker(Arc::new(WorkerLink::new(
            spawner,
            self.settings.worker,
            on_event,
        )));
        self
    }

    /// A long command's key: its parse and the root it resolves to (as the command will).
    fn long_key(&self, request: &Request) -> Option<LongKey> {
        let long = self.front.long_command(&request.argv)?;
        let env = Env::from_vars(&request.vars);
        let root = self
            .runner
            .roots
            .resolve(
                &roots::RootVars::from_vars(&request.vars),
                &request.cwd,
                &env,
                long.root_arg.as_deref(),
            )
            .ok()?;
        Some(LongKey {
            root,
            args: long.args,
            force: long.force,
        })
    }

    /// Registers `request`, whose client hears the job's stderr through `request.on_stderr`:
    /// a new job, a long command joined, or refused because another long command runs on the
    /// repository. `Busy` when [`CoreSettings::max_jobs`] are running, the core drains or its
    /// host closes; the host then runs the request elsewhere.
    pub fn register(&self, request: &Request) -> Result<Registration, Busy> {
        let long = self.long_key(request);
        self.jobs
            .submit(&request.argv, long, request.on_stderr.clone())
    }

    /// Runs `request` as the job of `ticket` (a [`Registration::New`]) on this thread, ends the
    /// job and hands its outcome to every client.
    pub fn run(&self, ticket: &Ticket, request: &Request) -> Outcome {
        let job = &ticket.job;
        let (outcome, panicked) = self.runner.run(job, request, self.front.as_ref());
        let state = if job.token.is_cancelled() {
            JobState::Cancelled
        } else if panicked || outcome.code == 1 {
            JobState::Failed
        } else {
            JobState::Done
        };
        self.jobs.finish(job, state, outcome.clone());
        outcome
    }

    /// Follows the job of `ticket` (a [`Registration::Joined`]) to its end: its outcome, or
    /// `None` once this client has left it.
    pub fn wait(&self, ticket: &Ticket) -> Option<Outcome> {
        ticket.job.wait_outcome(ticket.client)
    }

    /// What a refused long command answers: `[ace] error: <command> is already running (job N)`
    /// on stderr, exit 1.
    pub fn refusal(running: &Job) -> Outcome {
        Outcome {
            stdout: String::new(),
            stderr: format!(
                "[ace] error: {} is already running (job {})\n",
                running.command(),
                running.id
            ),
            code: 1,
        }
    }

    /// Registers `request` and answers it on this thread: runs a new job, follows a joined one,
    /// or answers a refusal.
    pub fn execute(&self, request: &Request) -> Result<Outcome, Busy> {
        Ok(match self.register(request)? {
            Registration::New(ticket) => self.run(&ticket, request),
            Registration::Joined(ticket) => self
                .wait(&ticket)
                .unwrap_or_else(|| Core::refusal(&ticket.job)),
            Registration::Refused(running) => Core::refusal(&running),
        })
    }

    /// The client of `ticket` is gone: a long command runs on detached when it was the last
    /// client, anything else is cancelled.
    pub fn leave(&self, ticket: &Ticket) {
        self.jobs.leave(ticket);
    }

    /// The client of `ticket` interrupted: the job is cancelled when it is the job's only client,
    /// otherwise that client leaves.
    pub fn interrupt(&self, ticket: &Ticket) {
        self.jobs.interrupt(ticket);
    }

    /// Cancels a running job. `false` when it is not running.
    pub fn cancel(&self, id: JobId) -> bool {
        self.jobs.cancel(id)
    }

    /// Cancels every running job.
    pub fn cancel_all(&self) {
        self.jobs.cancel_all();
    }

    /// The host closes: no more jobs, every running job but bulk builds is cancelled.
    pub fn close(&self) {
        self.jobs.close();
    }

    /// Whether nothing runs any more but jobs that never ended after their cancel.
    pub fn settled(&self) -> bool {
        self.jobs.settled()
    }

    /// The job that did not end after its cancel, when the core drains because of it (it takes
    /// no more jobs).
    pub fn draining(&self) -> Option<JobId> {
        self.jobs.draining()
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

    /// Releases the repositories that no running job uses and that have been idle for
    /// [`CoreSettings::repo_idle`] at `now`; returns how many.
    pub fn release_idle_repos(&self, now: Instant) -> usize {
        let busy: Vec<PathBuf> = self
            .jobs
            .list(false)
            .into_iter()
            .filter_map(|job| job.index)
            .collect();
        self.runner.repos.release_idle(now, &busy)
    }

    pub fn report(&self) -> CoreReport {
        CoreReport {
            served: self.jobs.served(),
            hybrid: self.jobs.hybrid_served(),
            model_loads: self.runner.embed.loads(),
            repos: self.runner.repos.stats(),
            memory: self.runner.repos.memory(),
            roots: self.runner.roots.counts(),
        }
    }
}
