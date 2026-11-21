//! Jobs: every piece of work in the core, its state, its ticks, and cancelling it.
//!
//! A job is registered before it runs and leaves the table when it ends; the last
//! [`FINISHED_KEPT`] finished jobs stay listed. A ticker thread compares each job's tick count
//! every second: a running job that has not ticked for the stall time is `stalled`, and one that
//! has not ticked for the cancel time is cancelled. A job that is `waiting` (for the writer gate
//! or another process's writer lock) or `loading` (a model) is never touched by the watchdog.

use ace_core::work::WorkToken;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// Finished jobs kept for listing.
pub const FINISHED_KEPT: usize = 20;

/// A number unique within one core's life.
pub type JobId = u64;

/// What a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JobKind {
    /// `search`, `refs`, `grep`, `locate`, `ls`, `stats`, `inspect`, `query`.
    Lookup,
    /// `embed`, `reindex`.
    Long,
    /// `cache`, `uninit`.
    Maintenance,
    /// Anything else (help, usage errors, hidden commands).
    Other,
}

impl JobKind {
    /// The kind of a command line, by its first word.
    pub fn of(argv: &[String]) -> JobKind {
        match argv.first().map(String::as_str) {
            Some("search" | "refs" | "grep" | "locate" | "ls" | "stats" | "inspect" | "query") => {
                JobKind::Lookup
            }
            Some("embed" | "reindex") => JobKind::Long,
            Some("cache" | "uninit") => JobKind::Maintenance,
            _ => JobKind::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::Lookup => "lookup",
            JobKind::Long => "long",
            JobKind::Maintenance => "maintenance",
            JobKind::Other => "other",
        }
    }
}

/// Where a job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Running,
    /// For the writer gate or another process's writer lock.
    Waiting,
    /// For a model to load.
    Loading,
    /// No tick for the stall time.
    Stalled,
    Cancelling,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_final(self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Failed | JobState::Cancelled
        )
    }
}

/// What a waiting job waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitsFor {
    /// Another job of this core holds the writer gate.
    Job(JobId),
    /// Another process holds the writer lock (its pid and command when it wrote them).
    Process {
        pid: Option<u32>,
        command: Option<String>,
    },
}

/// The changing part of a job.
#[derive(Debug, Clone)]
struct Status {
    state: JobState,
    waits_for: Option<WaitsFor>,
    progress: Option<String>,
    root: Option<PathBuf>,
    /// The tick count the watchdog last saw and when it last changed.
    seen_ticks: u64,
    last_tick: Instant,
    ended: Option<Instant>,
}

/// One job.
#[derive(Debug)]
pub struct Job {
    pub id: JobId,
    pub kind: JobKind,
    pub argv: Vec<String>,
    pub started: Instant,
    /// Cancels the job and counts its ticks.
    pub token: WorkToken,
    status: Mutex<Status>,
}

/// A job as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobInfo {
    pub id: JobId,
    pub kind: JobKind,
    pub argv: Vec<String>,
    pub state: JobState,
    pub waits_for: Option<WaitsFor>,
    pub progress: Option<String>,
    pub root: Option<PathBuf>,
}

impl Job {
    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn state(&self) -> JobState {
        self.status().state
    }

    pub fn info(&self) -> JobInfo {
        let status = self.status();
        JobInfo {
            id: self.id,
            kind: self.kind,
            argv: self.argv.clone(),
            state: status.state,
            waits_for: status.waits_for.clone(),
            progress: status.progress.clone(),
            root: status.root.clone(),
        }
    }

    /// The command as `ace <first word>`.
    pub fn command(&self) -> String {
        format!("ace {}", self.argv.first().map_or("", String::as_str))
    }

    /// `<command>, <progress>` for another job's wait line.
    pub fn describe(&self) -> String {
        match &self.status().progress {
            Some(progress) => format!("{}, {progress}", self.command()),
            None => self.command(),
        }
    }

    pub fn set_root(&self, root: PathBuf) {
        self.status().root = Some(root);
    }

    pub fn set_progress(&self, progress: String) {
        self.status().progress = Some(progress);
    }

    /// The job waits (gate or lock); the watchdog leaves it alone until it runs again.
    pub fn set_waiting(&self, waits_for: WaitsFor) {
        let mut status = self.status();
        if !status.state.is_final() && status.state != JobState::Cancelling {
            status.state = JobState::Waiting;
            status.waits_for = Some(waits_for);
        }
    }

    /// The job loads a model.
    pub fn set_loading(&self) {
        let mut status = self.status();
        if !status.state.is_final() && status.state != JobState::Cancelling {
            status.state = JobState::Loading;
        }
    }

    /// The job runs again after waiting, loading or stalling.
    pub fn set_running(&self) {
        let mut status = self.status();
        if matches!(
            status.state,
            JobState::Waiting | JobState::Loading | JobState::Stalled
        ) {
            status.state = JobState::Running;
            status.waits_for = None;
            status.seen_ticks = self.token.ticks();
            status.last_tick = Instant::now();
        }
    }

    /// Sets the token and marks the job cancelling. `false` when it had already ended.
    fn cancel(&self) -> bool {
        let mut status = self.status();
        if status.state.is_final() {
            return false;
        }
        status.state = JobState::Cancelling;
        // Fired under the status lock so the job cannot finish in between.
        self.token.cancel();
        true
    }

    fn finish(&self, state: JobState) {
        let mut status = self.status();
        status.state = state;
        status.waits_for = None;
        status.ended = Some(Instant::now());
    }

    /// One watchdog look: `true` when the job should be cancelled.
    fn watch(&self, now: Instant, timing: &Timing) -> bool {
        let mut status = self.status();
        let ticks = self.token.ticks();
        if ticks != status.seen_ticks {
            status.seen_ticks = ticks;
            status.last_tick = now;
            if status.state == JobState::Stalled {
                status.state = JobState::Running;
            }
            return false;
        }
        if !matches!(status.state, JobState::Running | JobState::Stalled) {
            // Waiting and loading do not count toward a stall.
            status.last_tick = now;
            return false;
        }
        let silent = now.duration_since(status.last_tick);
        if silent >= timing.cancel_after {
            return true;
        }
        if silent >= timing.stall_after {
            status.state = JobState::Stalled;
        }
        false
    }
}

/// The watchdog's times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How often the ticker looks.
    pub every: Duration,
    /// No tick for this long: stalled.
    pub stall_after: Duration,
    /// No tick for this long: cancelled.
    pub cancel_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            every: Duration::from_secs(1),
            stall_after: Duration::from_secs(30),
            cancel_after: Duration::from_secs(90),
        }
    }
}

/// More jobs than the core runs at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy;

#[derive(Debug, Default)]
struct Table {
    live: BTreeMap<JobId, Arc<Job>>,
    finished: VecDeque<Arc<Job>>,
    /// Jobs served by kind and final state, for the trace report.
    served: BTreeMap<(JobKind, &'static str), u64>,
}

#[derive(Debug)]
struct Shared {
    table: Mutex<Table>,
    next_id: AtomicU64,
    max_live: usize,
    timing: Timing,
    stop: AtomicBool,
}

/// The job table and its ticker.
#[derive(Debug)]
pub struct Jobs {
    shared: Arc<Shared>,
}

impl Jobs {
    /// A table that runs at most `max_live` jobs at once, with a ticker thread that ends when
    /// the table is dropped.
    pub fn new(max_live: usize, timing: Timing) -> Jobs {
        let shared = Arc::new(Shared {
            table: Mutex::new(Table::default()),
            next_id: AtomicU64::new(1),
            max_live,
            timing,
            stop: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&shared);
        // Best effort: without a ticker only the watchdog is missing.
        let _ = std::thread::Builder::new()
            .name("ace-core-ticker".into())
            .spawn(move || ticker(&weak, timing.every));
        Jobs { shared }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.shared
            .table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a job for `argv`, or `Busy` when the table is full.
    pub fn register(&self, argv: &[String]) -> Result<Arc<Job>, Busy> {
        let mut table = self.table();
        if table.live.len() >= self.shared.max_live {
            return Err(Busy);
        }
        let now = Instant::now();
        let job = Arc::new(Job {
            id: self.shared.next_id.fetch_add(1, Ordering::Relaxed),
            kind: JobKind::of(argv),
            argv: argv.to_vec(),
            started: now,
            token: WorkToken::new(),
            status: Mutex::new(Status {
                state: JobState::Running,
                waits_for: None,
                progress: None,
                root: None,
                seen_ticks: 0,
                last_tick: now,
                ended: None,
            }),
        });
        table.live.insert(job.id, Arc::clone(&job));
        Ok(job)
    }

    /// Ends `job` in `state` (final) and moves it to the finished list.
    pub fn finish(&self, job: &Job, state: JobState) {
        job.finish(state);
        let mut table = self.table();
        if let Some(job) = table.live.remove(&job.id) {
            let label = match state {
                JobState::Done => "done",
                JobState::Failed => "failed",
                _ => "cancelled",
            };
            *table.served.entry((job.kind, label)).or_default() += 1;
            table.finished.push_back(job);
            while table.finished.len() > FINISHED_KEPT {
                table.finished.pop_front();
            }
        }
    }

    /// Cancels a running job: sets its token, which interrupts its statement or model call in
    /// progress. `false` when no such job is running.
    pub fn cancel(&self, id: JobId) -> bool {
        let job = self.table().live.get(&id).cloned();
        job.is_some_and(|job| job.cancel())
    }

    /// Cancels every running job.
    pub fn cancel_all(&self) {
        let jobs: Vec<Arc<Job>> = self.table().live.values().cloned().collect();
        for job in jobs {
            job.cancel();
        }
    }

    pub fn get(&self, id: JobId) -> Option<Arc<Job>> {
        self.table().live.get(&id).cloned()
    }

    /// Running jobs, then up to [`FINISHED_KEPT`] finished ones when `all`.
    pub fn list(&self, all: bool) -> Vec<JobInfo> {
        let table = self.table();
        let mut out: Vec<JobInfo> = table.live.values().map(|job| job.info()).collect();
        if all {
            out.extend(table.finished.iter().map(|job| job.info()));
        }
        out
    }

    /// Jobs served so far as `(kind, final state, count)`.
    pub fn served(&self) -> Vec<(JobKind, &'static str, u64)> {
        self.table()
            .served
            .iter()
            .map(|((kind, state), count)| (*kind, *state, *count))
            .collect()
    }

    /// One watchdog pass (the ticker runs it every [`Timing::every`]).
    pub fn watch(&self) {
        self.shared.watch();
    }
}

impl Shared {
    fn watch(&self) {
        let jobs: Vec<Arc<Job>> = self
            .table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live
            .values()
            .cloned()
            .collect();
        let now = Instant::now();
        for job in jobs {
            if job.watch(now, &self.timing) {
                job.cancel();
            }
        }
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn ticker(shared: &Weak<Shared>, every: Duration) {
    loop {
        std::thread::sleep(every);
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        shared.watch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn kinds_follow_the_first_word() {
        assert_eq!(JobKind::of(&argv(&["search", "x"])), JobKind::Lookup);
        assert_eq!(JobKind::of(&argv(&["query", "x"])), JobKind::Lookup);
        assert_eq!(JobKind::of(&argv(&["embed"])), JobKind::Long);
        assert_eq!(
            JobKind::of(&argv(&["cache", "clear"])),
            JobKind::Maintenance
        );
        assert_eq!(JobKind::of(&argv(&["--help"])), JobKind::Other);
    }

    #[test]
    fn the_table_is_capped_and_finished_jobs_are_listed() {
        let jobs = Jobs::new(2, Timing::default());
        let a = jobs.register(&argv(&["search", "a"])).unwrap();
        let b = jobs.register(&argv(&["refs", "b"])).unwrap();
        assert_eq!(jobs.register(&argv(&["grep", "c"])).err(), Some(Busy));
        assert_ne!(a.id, b.id);
        jobs.finish(&a, JobState::Done);
        assert!(jobs.register(&argv(&["grep", "c"])).is_ok());
        assert_eq!(jobs.list(false).len(), 2);
        let all = jobs.list(true);
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].state, JobState::Done);
        assert_eq!(jobs.served(), vec![(JobKind::Lookup, "done", 1)]);
    }

    #[test]
    fn cancel_sets_the_token_of_a_running_job_only() {
        let jobs = Jobs::new(4, Timing::default());
        let job = jobs.register(&argv(&["search", "a"])).unwrap();
        assert!(jobs.cancel(job.id));
        assert!(job.token.is_cancelled());
        assert_eq!(job.state(), JobState::Cancelling);
        jobs.finish(&job, JobState::Cancelled);
        assert!(!jobs.cancel(job.id));
        assert!(!jobs.cancel(999));
    }

    #[test]
    fn the_watchdog_stalls_then_cancels_silent_jobs_but_not_waiting_ones() {
        let timing = Timing {
            every: Duration::from_secs(3600),
            stall_after: Duration::from_millis(30),
            cancel_after: Duration::from_millis(90),
        };
        let jobs = Jobs::new(4, timing);
        let silent = jobs.register(&argv(&["search", "a"])).unwrap();
        let waiting = jobs.register(&argv(&["search", "b"])).unwrap();
        let ticking = jobs.register(&argv(&["search", "c"])).unwrap();
        waiting.set_waiting(WaitsFor::Job(silent.id));
        std::thread::sleep(Duration::from_millis(40));
        ticking.token.tick();
        jobs.watch();
        assert_eq!(silent.state(), JobState::Stalled);
        assert_eq!(waiting.state(), JobState::Waiting);
        assert_eq!(ticking.state(), JobState::Running);
        // A tick brings a stalled job back.
        silent.token.tick();
        jobs.watch();
        assert_eq!(silent.state(), JobState::Running);
        std::thread::sleep(Duration::from_millis(100));
        jobs.watch();
        assert!(silent.token.is_cancelled());
        assert_eq!(silent.state(), JobState::Cancelling);
        assert!(!waiting.token.is_cancelled());
    }
}
