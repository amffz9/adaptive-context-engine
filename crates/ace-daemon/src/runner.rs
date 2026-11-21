//! Runner: runs one command line as a job, with the engine's own code, so that it prints and
//! returns what one-shot would.
//!
//! The front end's parse-and-execute body is handed to the core as an [`Execute`] function (the
//! core cannot depend on the binary). Runner calls it with the request's working directory and
//! environment and a [`JobParts`]: a host that lends kept connections and the kept matrix, a
//! loader backed by the [`SessionPool`], and hooks that are one-shot's [`StderrHooks`] writing into
//! the job, plus the job's token, its state and the writer gate. A panic is caught and answered as
//! an internal failure.

use crate::jobs::{Job, WaitsFor};
use crate::repos::Repos;
use crate::roots::{RootMemo, RootVars};
use crate::session_pool::{PooledLoader, SessionPool};
use crate::writer_gate::WriterGate;
use ace_core::envelope::CliError;
use ace_core::work::{Cancelled, WorkToken};
use ace_embed::EmbedderLoader;
use ace_engine::commands::EnvVars;
use ace_engine::host::IndexHost;
use ace_engine::indexer::{
    IndexHooks, IndexSummary, StderrHooks, Step, WriterTurn, writer_wait_line,
};
use ace_engine::location::Env;
use ace_store::vectors::VectorMatrix;
use ace_store::{LockWaitReport, Store, StoreResult};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// What one command printed and returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// The front end's body: runs `argv` for a request in `cwd` with `vars`, using `parts`.
pub type Execute = dyn Fn(&[String], &Path, &EnvVars, &JobParts) -> Outcome + Send + Sync;

/// Called with each stderr line a job writes, as it writes it.
pub type StderrListener = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Default)]
struct StderrBuffer {
    text: Vec<u8>,
    /// Bytes of the line being written.
    partial: Vec<u8>,
}

/// A job's stderr: kept for its outcome, and passed on line by line to a listener.
#[derive(Clone, Default)]
pub struct JobStderr {
    buffer: Arc<Mutex<StderrBuffer>>,
    listener: Option<StderrListener>,
}

impl std::fmt::Debug for JobStderr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobStderr").finish_non_exhaustive()
    }
}

impl JobStderr {
    fn new(listener: Option<StderrListener>) -> JobStderr {
        JobStderr {
            buffer: Arc::default(),
            listener,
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
        if let Some(listener) = &self.listener {
            for line in &lines {
                listener(line);
            }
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

/// The host side of one job: kept connections and matrices from [`Repos`], roots from the memo.
#[derive(Debug)]
struct JobHost {
    repos: Arc<Repos>,
    roots: Arc<RootMemo>,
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
        self.repos.checkout(db_path, repository_cap(root))
    }

    fn checkin(&self, store: Store) {
        self.repos.checkin(store);
    }

    fn vector_matrix(&self, store: &Store) -> StoreResult<Option<Arc<VectorMatrix>>> {
        self.repos.matrix(store)
    }
}

/// Everything a job's command runs with besides its arguments.
#[derive(Debug)]
pub struct JobParts {
    job: Arc<Job>,
    host: Arc<dyn IndexHost>,
    loader: PooledLoader,
    gate: Arc<WriterGate>,
    stderr: JobStderr,
}

impl JobParts {
    /// One-shot's hooks (`--quiet`, the progress intervals) writing into the job, with its token,
    /// its state and the writer gate.
    pub fn hooks(&self, quiet: bool, interval: Duration, embed_interval: Duration) -> JobHooks {
        JobHooks {
            inner: StderrHooks::new(quiet, interval, self.stderr.clone())
                .with_embed_interval(embed_interval)
                .with_token(self.job.token.clone()),
            job: Arc::clone(&self.job),
            gate: Arc::clone(&self.gate),
            quiet_waits: if quiet {
                self.stderr.listener.clone()
            } else {
                None
            },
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

/// One-shot's [`StderrHooks`] plus the job: progress and waits go into its state, and the
/// writer gate is taken before the writer lock.
pub struct JobHooks {
    inner: StderrHooks<JobStderr>,
    job: Arc<Job>,
    gate: Arc<WriterGate>,
    /// Under `--quiet` wait lines are not printed (as one-shot), but the request's listener
    /// still gets them, so an MCP client that asked for progress sees why its call waits.
    quiet_waits: Option<StderrListener>,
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
}

impl IndexHooks for JobHooks {
    fn progress(&mut self, done: usize, total: usize) {
        self.job.set_running();
        self.job.set_progress(format!("{done}/{total} files"));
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
        if let Some(listener) = &self.quiet_waits {
            listener(&writer_wait_line(report));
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
            quiet_waits,
        } = self;
        let guard = gate.acquire(index, job, &mut |line| {
            if let Some(listener) = quiet_waits {
                listener(line);
            }
            inner.notice(line);
        })?;
        Ok(Some(Box::new(guard)))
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
        self.job.set_progress(format!("{done}/{total} embedded"));
        self.inner.embed_progress(done, total);
    }
}

/// The parts of a core a job runs with.
#[derive(Debug, Clone)]
pub(crate) struct Runner {
    pub repos: Arc<Repos>,
    pub gate: Arc<WriterGate>,
    pub sessions: Arc<SessionPool>,
    pub roots: Arc<RootMemo>,
}

/// One command line, its working directory and environment.
#[derive(Clone)]
pub struct Request {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub vars: EnvVars,
    /// Gets each stderr line as it is written (MCP progress notifications).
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
        execute: &Execute,
    ) -> (Outcome, bool) {
        let stderr = JobStderr::new(request.on_stderr.clone());
        let parts = JobParts {
            job: Arc::clone(job),
            host: Arc::new(JobHost {
                repos: Arc::clone(&self.repos),
                roots: Arc::clone(&self.roots),
                root_vars: RootVars::from_vars(&request.vars),
            }),
            loader: PooledLoader::new(Arc::clone(&self.sessions), Arc::clone(job)),
            gate: Arc::clone(&self.gate),
            stderr: stderr.clone(),
        };
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute(&request.argv, &request.cwd, &request.vars, &parts)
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
                if let Some(listener) = &request.on_stderr {
                    listener(line.trim_end());
                }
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
