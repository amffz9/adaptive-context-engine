//! Runner: runs one command line as a job, with the engine's own code, so that it prints and
//! returns what one-shot would.
//!
//! The front end's parse-and-execute body is handed to the core as a [`FrontEnd`] (the core
//! cannot depend on the binary). Runner calls it with the request's working directory and
//! environment and a [`JobParts`]: a host that lends kept connections and the kept matrix (and
//! closes repositories before a deletion), a loader backed by the core's [`EmbedLink`], and hooks that
//! are one-shot's [`StderrHooks`] writing into the job, plus the job's token, its state, the
//! writer gate and the bulk slots. A panic is caught and answered as an internal failure.

use crate::embed_link::{EmbedLink, JobLoader};
use crate::jobs::{Job, JobKind, Jobs, Progress, WaitsFor};
use crate::repos::Repos;
use crate::roots::{RootMemo, RootVars};
use crate::turns::{BulkSlots, WriterGate};
use crate::watcher::WalkKey;
use ace_core::envelope::{CliError, ErrorCode};
use ace_core::work::{Cancelled, WorkToken};
use ace_embed::EmbedderLoader;
use ace_engine::commands::EnvVars;
use ace_engine::host::{IndexHost, Released};
use ace_engine::indexer::{
    BulkTurn, IndexHooks, IndexOptions, IndexSummary, StderrHooks, Step, WriterTurn,
    embed_progress_line, refresh_index, writer_wait_line,
};
use ace_engine::location::Env;
use ace_store::vectors::VectorMatrix;
use ace_store::{LockWaitReport, Store, StoreResult};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub use crate::jobs::StderrListener;

/// What one command printed and returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// What a long command is, as the front end parsed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongCommand {
    /// The parsed command and its arguments without the root (equal for two runs that would do
    /// the same work).
    pub args: String,
    /// `--root`, resolved by the core like any command's root.
    pub root_arg: Option<String>,
    /// `--force`.
    pub force: bool,
}

/// The front end: its parse-and-execute body, and what it parses a long command as.
pub trait FrontEnd: Send + Sync {
    /// Runs `argv` for a request in `cwd` with `vars`, using `parts`.
    fn execute(&self, argv: &[String], cwd: &Path, vars: &EnvVars, parts: &JobParts) -> Outcome;
    /// For `embed` and `reindex`: their parse, which makes two runs the same command or not.
    fn long_command(&self, argv: &[String]) -> Option<LongCommand>;
}

#[derive(Debug, Default)]
struct StderrBuffer {
    text: Vec<u8>,
    /// Bytes of the line being written.
    partial: Vec<u8>,
}

/// A job's stderr: kept for its outcome, and passed on line by line to the job's clients.
#[derive(Clone)]
pub struct JobStderr {
    buffer: Arc<Mutex<StderrBuffer>>,
    job: Arc<Job>,
}

impl std::fmt::Debug for JobStderr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobStderr").finish_non_exhaustive()
    }
}

impl JobStderr {
    fn new(job: Arc<Job>) -> JobStderr {
        JobStderr {
            buffer: Arc::default(),
            job,
        }
    }

    /// Everything written so far.
    pub fn text(&self) -> String {
        let buffer = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&buffer.text).into_owned()
    }
}

impl Write for JobStderr {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut lines = Vec::new();
        {
            let mut buffer = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
            buffer.text.extend_from_slice(bytes);
            for byte in bytes {
                if *byte == b'\n' {
                    lines.push(String::from_utf8_lossy(&buffer.partial).into_owned());
                    buffer.partial.clear();
                } else {
                    buffer.partial.push(*byte);
                }
            }
        }
        for line in &lines {
            self.job.broadcast(line);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `.ace.json` `daemonCacheMb` at `root`, in bytes: this repository's own memory cap.
fn repository_cap(root: &Path) -> Option<u64> {
    let text = std::fs::read(root.join(".ace.json")).ok()?;
    let config: serde_json::Value = serde_json::from_slice(&text).ok()?;
    let megabytes = config.get("daemonCacheMb")?.as_f64()?;
    (megabytes.is_finite() && megabytes >= 0.0).then_some((megabytes * 1024.0 * 1024.0) as u64)
}

/// The host side of one job: kept connections and matrices from [`Repos`], roots from the memo,
/// and closing repositories (cancelling the jobs on them) before a deletion.
#[derive(Debug)]
struct JobHost {
    job: Arc<Job>,
    jobs: Arc<Jobs>,
    repos: Arc<Repos>,
    roots: Arc<RootMemo>,
    embed: EmbedLink,
    root_vars: RootVars,
}

impl IndexHost for JobHost {
    fn resolve_root(
        &self,
        cwd: &Path,
        env: &Env,
        root_arg: Option<&str>,
    ) -> Result<PathBuf, CliError> {
        self.roots.resolve(&self.root_vars, cwd, env, root_arg)
    }

    fn checkout(&self, root: &Path, db_path: &Path) -> StoreResult<Store> {
        self.job.set_index(db_path);
        self.repos
            .checkout(db_path, repository_cap(root), Some(&self.job.token))
    }

    fn checkin(&self, store: Store) {
        self.repos.checkin(store);
    }

    fn vector_matrix(&self, store: &Store) -> StoreResult<Option<Arc<VectorMatrix>>> {
        self.repos.matrix(store)
    }

    /// Looks only at what the repository's watch saw change, when it can vouch for that.
    fn refresh(
        &self,
        root: &Path,
        store: &mut Store,
        hooks: &mut dyn IndexHooks,
        options: &IndexOptions,
    ) -> Result<IndexSummary, CliError> {
        let Some(watch) = self.repos.watch(store.path(), root) else {
            let refreshed = refresh_index(root, store, hooks, options, None)?;
            self.repos.walked(store.path(), root, refreshed.files);
            return Ok(refreshed.summary);
        };
        let key = WalkKey::of(options);
        let seen = watch.changed(&key);
        let refreshed = refresh_index(root, store, hooks, options, seen.changed.paths())?;
        watch.refreshed(&seen, &refreshed, key);
        Ok(refreshed.summary)
    }

    fn wrote_outside_refresh(&self, store: &Store) {
        self.repos.wrote_outside(store.path());
    }

    /// Refuses while a long command runs on one of `db_paths` (unless `force`, which cancels
    /// it), cancels the lookups on them, forgets idle models kept under their directories, and
    /// closes their repositories until the deletion is done.
    fn release(&self, db_paths: &[PathBuf], force: bool) -> Result<Released, CliError> {
        let users = self.jobs.using(db_paths, self.job.id);
        if !force && let Some(long) = users.iter().find(|job| job.kind == JobKind::Long) {
            let progress = long
                .info()
                .progress
                .map(|progress| format!(": {progress}"))
                .unwrap_or_default();
            return Err(CliError::new(
                ErrorCode::InUse,
                format!(
                    "{} is running on this index (job {}{progress}); nothing was deleted",
                    long.command(),
                    long.id
                ),
            ));
        }
        for job in &users {
            self.jobs.cancel(job.id);
        }
        for directory in db_paths.iter().filter_map(|path| path.parent()) {
            self.embed.forget_under(directory);
        }
        let closed = self
            .repos
            .close(db_paths, Some(&self.job.token))
            .map_err(|Cancelled| CliError::new(ErrorCode::Cancelled, "cancelled"))?;
        Ok(Box::new(closed))
    }
}

/// Everything a job's command runs with besides its arguments.
#[derive(Debug)]
pub struct JobParts {
    job: Arc<Job>,
    host: Arc<dyn IndexHost>,
    loader: JobLoader,
    gate: Arc<WriterGate>,
    bulk: Arc<BulkSlots>,
    stderr: JobStderr,
}

impl JobParts {
    /// One-shot's hooks (`--quiet`, the progress intervals) writing into the job, with its token,
    /// its state, the writer gate and the bulk slots.
    pub fn hooks(&self, quiet: bool, interval: Duration, embed_interval: Duration) -> JobHooks {
        JobHooks {
            inner: StderrHooks::new(quiet, interval, self.stderr.clone())
                .with_embed_interval(embed_interval)
                .with_token(self.job.token.clone()),
            job: Arc::clone(&self.job),
            gate: Arc::clone(&self.gate),
            bulk: Arc::clone(&self.bulk),
            quiet,
        }
    }

    pub fn host(&self) -> &Arc<dyn IndexHost> {
        &self.host
    }

    pub fn loader(&self) -> &dyn EmbedderLoader {
        &self.loader
    }

    pub fn job(&self) -> &Arc<Job> {
        &self.job
    }
}

/// One-shot's [`StderrHooks`] plus the job: progress and waits go into its state, the writer
/// gate is taken before the writer lock, and a bulk slot before a bulk build.
pub struct JobHooks {
    inner: StderrHooks<JobStderr>,
    job: Arc<Job>,
    gate: Arc<WriterGate>,
    bulk: Arc<BulkSlots>,
    /// Under `--quiet` wait lines are not printed (as one-shot), but the job's clients still get
    /// them, so an MCP client that asked for progress sees why its call waits.
    quiet: bool,
}

/// A held bulk slot; the job is no longer in a bulk build once it is dropped.
struct BulkHeld {
    _turn: crate::turns::Turn<()>,
    job: Arc<Job>,
}

impl Drop for BulkHeld {
    fn drop(&mut self) {
        self.job.set_in_bulk(false);
    }
}

/// Threads a bulk build parses on in a core, given how many bulk builds hold a slot with it
/// included. Alone it takes three quarters of the machine's cores: the quarter left keeps the
/// lookups served meanwhile, here or in another process, at their usual time (step 1.9 measured a
/// search at 24 ms instead of 135 ms during a CppCorpus rebuild on all 16 cores, for a
/// rebuild 3% longer). Beside another build each takes an equal share (half at
/// [`crate::turns::BULK_SLOTS`]). The count is taken once, when the build starts.
fn bulk_threads(running: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    if running <= 1 {
        cores - cores / 4
    } else {
        cores.div_ceil(running)
    }
}

impl std::fmt::Debug for JobHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobHooks")
            .field("job", &self.job.id)
            .finish_non_exhaustive()
    }
}

impl JobHooks {
    /// The resolved root once the command has found it.
    pub fn label(&self) -> Option<String> {
        self.inner.label.clone()
    }

    /// A wait line: printed as one-shot would (not under `--quiet`), and passed to the job's
    /// clients even under `--quiet`.
    fn wait_line(inner: &mut StderrHooks<JobStderr>, job: &Job, quiet: bool, line: &str) {
        if quiet {
            job.announce(line);
        }
        inner.notice(line);
    }
}

impl IndexHooks for JobHooks {
    fn progress(&mut self, done: usize, total: usize) {
        self.job.set_running();
        self.job.set_progress(Progress {
            done,
            total,
            unit: "files",
        });
        self.inner.progress(done, total);
    }

    fn writer_wait(&mut self, report: &LockWaitReport) {
        self.job.set_waiting(WaitsFor::Process {
            pid: report.holder.as_ref().map(|holder| holder.pid),
            command: report
                .holder
                .as_ref()
                .and_then(|holder| holder.command.clone()),
        });
        if self.quiet {
            self.job.announce(&writer_wait_line(report));
        }
        self.inner.writer_wait(report);
    }

    fn token(&self) -> Option<&WorkToken> {
        Some(&self.job.token)
    }

    fn tick(&mut self, step: Step) {
        self.inner.tick(step);
    }

    fn writer_turn(&mut self, index: &Path) -> Result<Option<WriterTurn>, Cancelled> {
        let JobHooks {
            inner,
            job,
            gate,
            quiet,
            ..
        } = self;
        let guard = gate.acquire(&index.to_path_buf(), job, &mut |line| {
            JobHooks::wait_line(inner, job, *quiet, line);
        })?;
        Ok(Some(Box::new(guard)))
    }

    fn bulk_turn(&mut self) -> Result<Option<BulkTurn>, Cancelled> {
        let JobHooks {
            inner,
            job,
            bulk,
            quiet,
            ..
        } = self;
        let turn = bulk.acquire(&(), job, &mut |line| {
            JobHooks::wait_line(inner, job, *quiet, line);
        })?;
        job.set_in_bulk(true);
        let running = bulk.holders(&()).len();
        Ok(Some(BulkTurn {
            threads: bulk_threads(running),
            held: Box::new(BulkHeld {
                _turn: turn,
                job: Arc::clone(job),
            }),
        }))
    }

    fn root(&mut self, root: &Path) {
        self.job.set_root(root.to_path_buf());
        self.inner.root(root);
    }

    fn indexed(&mut self, summary: &IndexSummary) {
        self.inner.indexed(summary);
    }

    fn trace(&mut self, line: &str) {
        self.inner.trace(line);
    }

    fn notice(&mut self, line: &str) {
        self.inner.notice(line);
    }

    fn blocked(&mut self, line: &str) {
        self.inner.blocked(line);
    }

    fn shows_notices(&self) -> bool {
        self.inner.shows_notices()
    }

    fn embed_progress(&mut self, done: usize, total: usize) {
        self.job.set_progress(Progress {
            done,
            total,
            unit: "embedded",
        });
        self.job.keep_line(&embed_progress_line(done, total));
        self.inner.embed_progress(done, total);
    }

    fn answered(&mut self, mode: &str) {
        self.job.set_answer_mode(mode);
    }
}

/// The parts of a core a job runs with.
#[derive(Debug, Clone)]
pub(crate) struct Runner {
    pub jobs: Arc<Jobs>,
    pub repos: Arc<Repos>,
    pub gate: Arc<WriterGate>,
    pub bulk: Arc<BulkSlots>,
    pub embed: EmbedLink,
    pub roots: Arc<RootMemo>,
}

/// One command line, its working directory and environment.
#[derive(Clone)]
pub struct Request {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub vars: EnvVars,
    /// The client's: gets each stderr line of the job as it is written (MCP progress
    /// notifications), from the moment the request is registered or joins.
    pub on_stderr: Option<StderrListener>,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("argv", &self.argv)
            .field("cwd", &self.cwd)
            .finish_non_exhaustive()
    }
}

impl Runner {
    /// Runs `request` as `job` on this thread. stderr is what the command's hooks wrote, then
    /// what the outcome adds; a panic becomes `[ace] error: internal error: …` with exit 1.
    pub(crate) fn run(
        &self,
        job: &Arc<Job>,
        request: &Request,
        front: &dyn FrontEnd,
    ) -> (Outcome, bool) {
        let stderr = JobStderr::new(Arc::clone(job));
        let parts = JobParts {
            job: Arc::clone(job),
            host: Arc::new(JobHost {
                job: Arc::clone(job),
                jobs: Arc::clone(&self.jobs),
                repos: Arc::clone(&self.repos),
                roots: Arc::clone(&self.roots),
                embed: self.embed.clone(),
                root_vars: RootVars::from_vars(&request.vars),
            }),
            loader: self.embed.loader(job),
            gate: Arc::clone(&self.gate),
            bulk: Arc::clone(&self.bulk),
            stderr: stderr.clone(),
        };
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            front.execute(&request.argv, &request.cwd, &request.vars, &parts)
        }));
        match ran {
            Ok(outcome) => (
                Outcome {
                    stderr: format!("{}{}", stderr.text(), outcome.stderr),
                    ..outcome
                },
                false,
            ),
            Err(panic) => {
                let message = panic
                    .downcast_ref::<&str>()
                    .map(|text| text.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a command panicked".to_string());
                let line = format!("[ace] error: internal error: {message}\n");
                job.broadcast(line.trim_end());
                (
                    Outcome {
                        stdout: String::new(),
                        stderr: format!("{}{line}", stderr.text()),
                        code: 1,
                    },
                    true,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::bulk_threads;

    #[test]
    fn a_lone_bulk_build_leaves_a_quarter_of_the_cores_and_two_share_them() {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        assert_eq!(bulk_threads(1), cores - cores / 4);
        assert_eq!(bulk_threads(0), bulk_threads(1));
        assert!(bulk_threads(1) >= 1);
        assert_eq!(bulk_threads(2), cores.div_ceil(2));
    }
}
