//! Jobs: every piece of work in the core, its state, its ticks, its clients, and cancelling it.
//!
//! A job is registered before it runs and leaves the table when it ends; the last
//! [`FINISHED_KEPT`] finished jobs stay listed. At most one long command (`embed`, `reindex`) runs
//! per repository: the same command with the same arguments joins it, anything else is refused
//! with its id. A job has clients that get its stderr lines as they come; a long command whose
//! clients all leave keeps running detached, a lookup whose client leaves is cancelled, and an
//! interrupt from a job's only client cancels it.
//!
//! A ticker thread compares each job's tick count every second: a running job that has not ticked
//! for the stall time is `stalled`, and one that has not ticked for the cancel time is cancelled.
//! A job that is `waiting` (for a writer or bulk turn, or another process's writer lock) or
//! `loading` (a model) is never touched by the watchdog. A job still not ended some time after it
//! was cancelled (a thread blocked where no cancel reaches) makes the core drain: it accepts no
//! more jobs, and its host serves them elsewhere. A job inside a model call in the embedding
//! worker gets longer first, because the worker ends itself when a call does not stop, which ends
//! the call.

use crate::runner::Outcome;
use ace_core::work::WorkToken;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// Finished jobs kept for listing.
pub const FINISHED_KEPT: usize = 20;

/// A number unique within one core's life.
pub type JobId = u64;

/// One client of a job, unique within the job.
pub type ClientId = u64;

/// One line of a job's, as its clients hear it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobLine<'a> {
    pub text: &'a str,
    /// The command wrote it to its stderr, as one-shot prints it. Otherwise it is for the
    /// job's clients only: a wait line under `--quiet`, or the latest line replayed to a client
    /// that joins.
    pub printed: bool,
}

/// Called with each line a job writes or announces, as it does.
pub type StderrListener = Arc<dyn Fn(JobLine<'_>) + Send + Sync>;

/// How far a job has got: `done` of `total` `unit` (`120/900 files`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub unit: &'static str,
}

impl std::fmt::Display for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{} {}", self.done, self.total, self.unit)
    }
}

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
    /// For a writer or bulk turn, or another process's writer lock.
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
    /// Another job of this core holds the writer turn or a bulk slot.
    Job(JobId),
    /// Another process holds the writer lock (its pid and command when it wrote them).
    Process {
        pid: Option<u32>,
        command: Option<String>,
    },
}

/// What makes two long commands the same: the parsed command and its arguments, and the
/// resolved root they run on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongKey {
    pub root: PathBuf,
    /// The parsed command line without its root (the front end's rendering of it).
    pub args: String,
    /// `--force` was given: never joins a running command.
    pub force: bool,
}

/// A client attached to a job.
#[derive(Clone)]
struct Client {
    id: ClientId,
    listener: Option<StderrListener>,
}

/// The changing part of a job.
#[derive(Clone)]
struct Status {
    state: JobState,
    waits_for: Option<WaitsFor>,
    progress: Option<Progress>,
    /// The last stderr line, for a client that joins.
    last_line: Option<String>,
    root: Option<PathBuf>,
    /// The index file the job's connection is to.
    index: Option<PathBuf>,
    /// Holds a bulk slot (a full index or rebuild is running).
    in_bulk: bool,
    clients: Vec<Client>,
    next_client: ClientId,
    /// Every client left a long command, which runs on.
    detached: bool,
    /// The tick count the watchdog last saw and when it last changed.
    seen_ticks: u64,
    last_tick: Instant,
    cancelled_at: Option<Instant>,
    ended: Option<Instant>,
    /// Model calls in progress in the embedding worker.
    model_calls: usize,
    /// The job has made a model call in the embedding worker.
    embedded: bool,
    /// The command answered in hybrid mode (a `query` that used vectors and words).
    hybrid: bool,
}

/// One job.
pub struct Job {
    pub id: JobId,
    pub kind: JobKind,
    pub argv: Vec<String>,
    /// A long command's identity, for joining and refusing.
    pub long: Option<LongKey>,
    pub started: Instant,
    /// Cancels the job and counts its ticks.
    pub token: WorkToken,
    status: Mutex<Status>,
    outcome: Mutex<Option<Outcome>>,
    ended: Condvar,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("argv", &self.argv)
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

/// A job as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobInfo {
    pub id: JobId,
    pub kind: JobKind,
    pub argv: Vec<String>,
    pub state: JobState,
    pub waits_for: Option<WaitsFor>,
    pub progress: Option<Progress>,
    pub root: Option<PathBuf>,
    pub index: Option<PathBuf>,
    /// Clients attached now.
    pub clients: usize,
    pub detached: bool,
}

/// What [`Jobs::submit`] did with a request.
#[derive(Debug)]
pub enum Registration {
    /// A new job; the caller runs it.
    New(Ticket),
    /// The same long command was running: the caller follows that job to its end.
    Joined(Ticket),
    /// Another long command (or the same with other arguments, or any `--force`) runs on the
    /// repository: this job.
    Refused(Arc<Job>),
}

/// A client's hold on a job.
#[derive(Debug, Clone)]
pub struct Ticket {
    pub job: Arc<Job>,
    pub client: ClientId,
}

impl Job {
    fn new(id: JobId, argv: &[String], long: Option<LongKey>) -> Job {
        let now = Instant::now();
        Job {
            id,
            kind: JobKind::of(argv),
            argv: argv.to_vec(),
            long,
            started: now,
            token: WorkToken::new(),
            status: Mutex::new(Status {
                state: JobState::Running,
                waits_for: None,
                progress: None,
                last_line: None,
                root: None,
                index: None,
                in_bulk: false,
                clients: Vec::new(),
                next_client: 1,
                detached: false,
                seen_ticks: 0,
                last_tick: now,
                cancelled_at: None,
                ended: None,
                model_calls: 0,
                embedded: false,
                hybrid: false,
            }),
            outcome: Mutex::new(None),
            ended: Condvar::new(),
        }
    }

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
            progress: status.progress,
            root: status.root.clone(),
            index: status.index.clone(),
            clients: status.clients.len(),
            detached: status.detached,
        }
    }

    /// The command as `ace <first word>`.
    pub fn command(&self) -> String {
        format!("ace {}", self.argv.first().map_or("", String::as_str))
    }

    /// `<command>, <progress>` for another job's wait line.
    pub fn describe(&self) -> String {
        match self.status().progress {
            Some(progress) => format!("{}, {progress}", self.command()),
            None => self.command(),
        }
    }

    /// A full index or rebuild: `reindex`, or a job holding a bulk slot. A host lets these
    /// finish when it closes.
    pub fn is_bulk_build(&self) -> bool {
        self.argv.first().map(String::as_str) == Some("reindex") || self.holds_bulk_slot()
    }

    /// The job holds one of the core's bulk-build slots now.
    pub fn holds_bulk_slot(&self) -> bool {
        self.status().in_bulk
    }

    pub fn set_root(&self, root: PathBuf) {
        self.status().root = Some(root);
    }

    /// The job's connection is to the index file `index`.
    pub fn set_index(&self, index: &Path) {
        self.status().index = Some(index.to_path_buf());
    }

    /// Whether the job's connection is to one of `indexes`.
    pub fn uses_any(&self, indexes: &[PathBuf]) -> bool {
        self.status()
            .index
            .as_ref()
            .is_some_and(|index| indexes.contains(index))
    }

    pub(crate) fn set_in_bulk(&self, in_bulk: bool) {
        self.status().in_bulk = in_bulk;
    }

    pub fn set_progress(&self, progress: Progress) {
        self.status().progress = Some(progress);
    }

    /// How far the job has got.
    pub fn progress(&self) -> Option<Progress> {
        self.status().progress
    }

    /// The job waits (gate, slot or lock); the watchdog leaves it alone until it runs again.
    pub fn set_waiting(&self, waits_for: WaitsFor) {
        let mut status = self.status();
        if !status.state.is_final() && status.state != JobState::Cancelling {
            status.state = JobState::Waiting;
            status.waits_for = Some(waits_for);
        }
    }

    /// The job is inside a model call in the embedding worker until the guard is dropped.
    pub fn model_call(&self) -> ModelCall<'_> {
        let mut status = self.status();
        status.model_calls += 1;
        status.embedded = true;
        drop(status);
        ModelCall { job: self }
    }

    /// The command answered in `mode` (`lexical`, `hybrid`, `dense`).
    pub fn set_answer_mode(&self, mode: &str) {
        self.status().hybrid = mode == "hybrid";
    }

    /// Whether the job answered in hybrid mode with a vector from the embedding worker.
    pub fn answered_hybrid(&self) -> bool {
        let status = self.status();
        status.hybrid && status.embedded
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

    /// Attaches a client that gets every stderr line from now on, starting with the last one
    /// written (the job's latest progress).
    pub fn attach(&self, listener: Option<StderrListener>) -> ClientId {
        let (id, last_line) = {
            let mut status = self.status();
            let id = status.next_client;
            status.next_client += 1;
            status.clients.push(Client {
                id,
                listener: listener.clone(),
            });
            status.detached = false;
            (id, status.last_line.clone())
        };
        if let (Some(listener), Some(line)) = (listener, last_line) {
            listener(JobLine {
                text: &line,
                printed: false,
            });
        }
        id
    }

    /// Detaches `client`; the clients left.
    fn detach(&self, client: ClientId) -> usize {
        let mut status = self.status();
        status.clients.retain(|attached| attached.id != client);
        let left = status.clients.len();
        if left == 0 && !status.state.is_final() {
            status.detached = true;
        }
        left
    }

    /// Whether `client` is attached.
    pub fn has_client(&self, client: ClientId) -> bool {
        self.status()
            .clients
            .iter()
            .any(|attached| attached.id == client)
    }

    /// Passes one stderr line to every attached client and keeps it for those who join later.
    pub fn broadcast(&self, line: &str) {
        self.tell(line, true);
    }

    /// Passes a line the command does not print (a wait line under `--quiet`) to every attached
    /// client, and keeps it for those who join later.
    pub fn announce(&self, line: &str) {
        self.tell(line, false);
    }

    /// Keeps a line for clients who join later without passing it to the attached ones: the
    /// job's latest progress, which the command itself prints only every few seconds.
    pub fn keep_line(&self, line: &str) {
        self.status().last_line = Some(line.to_string());
    }

    fn tell(&self, line: &str, printed: bool) {
        let listeners: Vec<StderrListener> = {
            let mut status = self.status();
            status.last_line = Some(line.to_string());
            status
                .clients
                .iter()
                .filter_map(|client| client.listener.clone())
                .collect()
        };
        for listener in listeners {
            listener(JobLine {
                text: line,
                printed,
            });
        }
    }

    /// Sets the token and marks the job cancelling. `false` when it had already ended.
    fn cancel(&self) -> bool {
        let mut status = self.status();
        if status.state.is_final() {
            return false;
        }
        if status.state != JobState::Cancelling {
            status.state = JobState::Cancelling;
            status.cancelled_at = Some(Instant::now());
        }
        // Fired under the status lock so the job cannot finish in between.
        self.token.cancel();
        true
    }

    fn finish(&self, state: JobState, outcome: Outcome) {
        {
            let mut status = self.status();
            status.state = state;
            status.waits_for = None;
            status.ended = Some(Instant::now());
        }
        *self.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        self.ended.notify_all();
    }

    /// Waits for the job's outcome while `client` stays attached; `None` once it has left.
    pub fn wait_outcome(&self, client: ClientId) -> Option<Outcome> {
        let mut outcome = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(outcome) = outcome.as_ref() {
                return Some(outcome.clone());
            }
            if !self.has_client(client) {
                return None;
            }
            outcome = self
                .ended
                .wait_timeout(outcome, Duration::from_millis(100))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// One watchdog look.
    fn watch(&self, now: Instant, timing: &Timing) -> Verdict {
        let mut status = self.status();
        if status.state == JobState::Cancelling {
            let limit = if status.model_calls > 0 {
                timing.end_after_cancel + timing.model_call_grace
            } else {
                timing.end_after_cancel
            };
            let stuck = status
                .cancelled_at
                .is_some_and(|at| now.duration_since(at) >= limit);
            return if stuck { Verdict::Stuck } else { Verdict::Fine };
        }
        let ticks = self.token.ticks();
        if ticks != status.seen_ticks {
            status.seen_ticks = ticks;
            status.last_tick = now;
            if status.state == JobState::Stalled {
                status.state = JobState::Running;
            }
            return Verdict::Fine;
        }
        if !matches!(status.state, JobState::Running | JobState::Stalled) {
            // Waiting and loading do not count toward a stall.
            status.last_tick = now;
            return Verdict::Fine;
        }
        let silent = now.duration_since(status.last_tick);
        if silent >= timing.cancel_after {
            return Verdict::Cancel;
        }
        if silent >= timing.stall_after {
            status.state = JobState::Stalled;
        }
        Verdict::Fine
    }
}

/// A job's model call in the embedding worker, while it lasts.
#[derive(Debug)]
pub struct ModelCall<'a> {
    job: &'a Job,
}

impl Drop for ModelCall<'_> {
    fn drop(&mut self) {
        self.job.status().model_calls -= 1;
    }
}

/// What one watchdog look found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Fine,
    /// No tick for the cancel time.
    Cancel,
    /// Still not ended long after it was cancelled.
    Stuck,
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
    /// Not ended this long after a cancel: the core drains.
    pub end_after_cancel: Duration,
    /// Longer for a job inside a model call: the worker ends itself when a call has not stopped
    /// 10 s after its `terminate`, which ends the call.
    pub model_call_grace: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            every: Duration::from_secs(1),
            stall_after: Duration::from_secs(30),
            cancel_after: Duration::from_secs(90),
            end_after_cancel: Duration::from_secs(10),
            model_call_grace: Duration::from_secs(10),
        }
    }
}

/// The core takes no job: it runs as many as it may, it is draining, or its host is closing. The
/// host serves the request elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy;

#[derive(Debug, Default)]
struct Table {
    live: BTreeMap<JobId, Arc<Job>>,
    finished: VecDeque<Arc<Job>>,
    /// Jobs served by kind and final state, for the trace report.
    served: BTreeMap<(JobKind, &'static str), u64>,
    /// Jobs done that answered in hybrid mode with a vector from the embedding worker.
    hybrid: u64,
}

#[derive(Debug)]
struct Shared {
    table: Mutex<Table>,
    next_id: AtomicU64,
    max_live: usize,
    timing: Timing,
    stop: AtomicBool,
    /// The job that did not end after its cancel (0: none); the core takes no more jobs.
    stuck: AtomicU64,
    /// The host is closing: no more jobs.
    closing: AtomicBool,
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
            stuck: AtomicU64::new(0),
            closing: AtomicBool::new(false),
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

    /// Whether new jobs are refused: draining after a stuck job, or the host closing.
    fn refusing(&self) -> bool {
        self.draining().is_some() || self.shared.closing.load(Ordering::Relaxed)
    }

    /// Registers a job for `argv` with no clients and no long key, or `Busy`.
    pub fn register(&self, argv: &[String]) -> Result<Arc<Job>, Busy> {
        let mut table = self.table();
        if self.refusing() || table.live.len() >= self.shared.max_live {
            return Err(Busy);
        }
        Ok(self.insert(&mut table, argv, None))
    }

    fn insert(&self, table: &mut Table, argv: &[String], long: Option<LongKey>) -> Arc<Job> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let job = Arc::new(Job::new(id, argv, long));
        table.live.insert(job.id, Arc::clone(&job));
        job
    }

    /// Registers a request whose client hears stderr through `listener`. A long command (with
    /// its `long` key) joins the same command running on the same root, and is refused while any
    /// other long command runs there (or with `--force` while one runs). `Busy` when the table
    /// is full (joining needs no room), the core drains or its host closes.
    pub fn submit(
        &self,
        argv: &[String],
        long: Option<LongKey>,
        listener: Option<StderrListener>,
    ) -> Result<Registration, Busy> {
        let mut table = self.table();
        if self.refusing() {
            return Err(Busy);
        }
        if let Some(key) = &long {
            let running = table
                .live
                .values()
                .find(|job| {
                    job.long
                        .as_ref()
                        .is_some_and(|other| other.root == key.root)
                })
                .cloned();
            if let Some(running) = running {
                let joinable = running.long.as_ref().is_some_and(|other| {
                    other.args == key.args && !key.force && running.state() != JobState::Cancelling
                });
                drop(table);
                if !joinable {
                    return Ok(Registration::Refused(running));
                }
                let client = running.attach(listener);
                return Ok(Registration::Joined(Ticket {
                    job: running,
                    client,
                }));
            }
        }
        if table.live.len() >= self.shared.max_live {
            return Err(Busy);
        }
        let job = self.insert(&mut table, argv, long);
        drop(table);
        let client = job.attach(listener);
        Ok(Registration::New(Ticket { job, client }))
    }

    /// Ends `job` in `state` (final) with `outcome`, which every client waiting on it gets, and
    /// moves it to the finished list.
    pub fn finish(&self, job: &Job, state: JobState, outcome: Outcome) {
        job.finish(state, outcome);
        let mut table = self.table();
        if let Some(job) = table.live.remove(&job.id) {
            let label = match state {
                JobState::Done => "done",
                JobState::Failed => "failed",
                _ => "cancelled",
            };
            *table.served.entry((job.kind, label)).or_default() += 1;
            if state == JobState::Done && job.answered_hybrid() {
                table.hybrid += 1;
            }
            table.finished.push_back(job);
            while table.finished.len() > FINISHED_KEPT {
                table.finished.pop_front();
            }
        }
    }

    /// The client of `ticket` is gone (killed, connection lost). A long command, or a job in a
    /// bulk build, runs on detached when it was the last client; anything else is cancelled.
    pub fn leave(&self, ticket: &Ticket) {
        let left = ticket.job.detach(ticket.client);
        let keeps_running = ticket.job.kind == JobKind::Long || ticket.job.is_bulk_build();
        if left == 0 && !keeps_running {
            ticket.job.cancel();
        }
    }

    /// The client of `ticket` interrupted (Ctrl-C, an MCP cancellation): the job is cancelled
    /// when that client is its only one, as interrupting a one-shot would; otherwise only that
    /// client leaves.
    pub fn interrupt(&self, ticket: &Ticket) {
        let sole = {
            let status = ticket.job.status();
            status.clients.len() == 1 && status.clients[0].id == ticket.client
        };
        if sole {
            ticket.job.cancel();
        }
        ticket.job.detach(ticket.client);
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

    /// The host closes: no more jobs; every running job but bulk builds is cancelled (a bulk
    /// build is let finish, so its work is not lost).
    pub fn close(&self) {
        self.shared.closing.store(true, Ordering::Relaxed);
        let jobs: Vec<Arc<Job>> = self.table().live.values().cloned().collect();
        for job in jobs {
            if !job.is_bulk_build() {
                job.cancel();
            }
        }
    }

    /// Whether nothing runs any more but jobs stuck after their cancel (which no host can wait
    /// for).
    pub fn settled(&self) -> bool {
        let now = Instant::now();
        let timing = self.shared.timing;
        self.table().live.values().all(|job| {
            let status = job.status();
            status.state == JobState::Cancelling
                && status
                    .cancelled_at
                    .is_some_and(|at| now.duration_since(at) >= timing.end_after_cancel)
        })
    }

    /// The job that did not end after its cancel, when the core drains because of it.
    pub fn draining(&self) -> Option<JobId> {
        match self.shared.stuck.load(Ordering::Relaxed) {
            0 => None,
            id => Some(id),
        }
    }

    pub fn get(&self, id: JobId) -> Option<Arc<Job>> {
        self.table().live.get(&id).cloned()
    }

    /// Running jobs whose connection is to one of `indexes`, except `except`.
    pub fn using(&self, indexes: &[PathBuf], except: JobId) -> Vec<Arc<Job>> {
        self.table()
            .live
            .values()
            .filter(|job| job.id != except && job.uses_any(indexes))
            .cloned()
            .collect()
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

    /// Jobs done that answered in hybrid mode with a vector from the embedding worker.
    pub fn hybrid_served(&self) -> u64 {
        self.table().hybrid
    }

    /// One watchdog pass (the ticker runs it every [`Timing::every`]).
    pub fn watch(&self) {
        self.shared.watch();
    }
}

impl Shared {
    fn watch(&self) {
        self.watch_at(Instant::now());
    }

    fn watch_at(&self, now: Instant) {
        let jobs: Vec<Arc<Job>> = self
            .table
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .live
            .values()
            .cloned()
            .collect();
        for job in jobs {
            match job.watch(now, &self.timing) {
                Verdict::Fine => {}
                Verdict::Cancel => {
                    job.cancel();
                }
                Verdict::Stuck => {
                    let _ = self.stuck.compare_exchange(
                        0,
                        job.id,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                }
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

    fn done() -> Outcome {
        Outcome::default()
    }

    fn key(root: &str, args: &str, force: bool) -> Option<LongKey> {
        Some(LongKey {
            root: PathBuf::from(root),
            args: args.to_string(),
            force,
        })
    }

    /// Command classification determines whether disconnecting cancels or detaches work.
    #[test]
    fn kinds_follow_the_first_word() {
        assert_eq!(JobKind::of(&argv(&["search", "x"])), JobKind::Lookup);
        assert_eq!(JobKind::of(&argv(&["query", "x"])), JobKind::Lookup);
        assert_eq!(JobKind::of(&argv(&["embed"])), JobKind::Long);
        assert_eq!(
            JobKind::of(&argv(&["cache", "clear"])),
            JobKind::Maintenance
        );
        assert_eq!(JobKind::of(&argv(&["uninit"])), JobKind::Maintenance);
        assert_eq!(JobKind::of(&argv(&["--help"])), JobKind::Other);
    }

    /// Finished jobs must remain visible without consuming admission slots.
    #[test]
    fn the_table_is_capped_and_finished_jobs_are_listed() {
        let jobs = Jobs::new(2, Timing::default());
        let a = jobs.register(&argv(&["search", "a"])).unwrap();
        let b = jobs.register(&argv(&["refs", "b"])).unwrap();
        assert_eq!(jobs.register(&argv(&["grep", "c"])).err(), Some(Busy));
        assert_ne!(a.id, b.id);
        jobs.finish(&a, JobState::Done, done());
        assert!(jobs.register(&argv(&["grep", "c"])).is_ok());
        assert_eq!(jobs.list(false).len(), 2);
        let all = jobs.list(true);
        assert_eq!(all.len(), 3);
        assert_eq!(all[2].state, JobState::Done);
        assert_eq!(jobs.served(), vec![(JobKind::Lookup, "done", 1)]);
    }

    /// Late cancellation must leave completed jobs alone and report that nothing changed.
    #[test]
    fn cancel_sets_the_token_of_a_running_job_only() {
        let jobs = Jobs::new(4, Timing::default());
        let job = jobs.register(&argv(&["search", "a"])).unwrap();
        assert!(jobs.cancel(job.id));
        assert!(job.token.is_cancelled());
        assert_eq!(job.state(), JobState::Cancelling);
        jobs.finish(&job, JobState::Cancelled, done());
        assert!(!jobs.cancel(job.id));
        assert!(!jobs.cancel(999));
    }

    /// The same long command joins (and hears the latest line first, a kept one included); a
    /// different one, the same one with other arguments, or any `--force` is refused with the
    /// running job; another root is independent.
    #[test]
    fn long_commands_join_or_are_refused() {
        let jobs = Jobs::new(4, Timing::default());
        let Ok(Registration::New(first)) =
            jobs.submit(&argv(&["embed"]), key("/r", "embed", false), None)
        else {
            panic!("a new job");
        };
        first.job.broadcast("Embedding 0/9000\u{2026}");
        first.job.keep_line("Embedding 1200/9000\u{2026}");
        let heard = Arc::new(Mutex::new(Vec::<String>::new()));
        let listener: StderrListener = {
            let heard = Arc::clone(&heard);
            Arc::new(move |line: JobLine<'_>| heard.lock().unwrap().push(line.text.to_string()))
        };
        let Ok(Registration::Joined(joined)) =
            jobs.submit(&argv(&["embed"]), key("/r", "embed", false), Some(listener))
        else {
            panic!("joined");
        };
        assert_eq!(joined.job.id, first.job.id);
        assert_eq!(*heard.lock().unwrap(), ["Embedding 1200/9000\u{2026}"]);
        first.job.broadcast("Embedding 1300/9000\u{2026}");
        assert_eq!(heard.lock().unwrap().len(), 2);
        for (words, args, force) in [
            (&["embed", "--force"][..], "embed force", true),
            (&["reindex"][..], "reindex", false),
            (&["embed", "--model", "m"][..], "embed m", false),
        ] {
            match jobs.submit(&argv(words), key("/r", args, force), None) {
                Ok(Registration::Refused(running)) => assert_eq!(running.id, first.job.id),
                other => panic!("{words:?} not refused: {other:?}"),
            }
        }
        assert!(matches!(
            jobs.submit(&argv(&["reindex"]), key("/other", "reindex", false), None),
            Ok(Registration::New(_))
        ));
        // Both clients get the outcome.
        let waiter = {
            let joined = joined.clone();
            std::thread::spawn(move || joined.job.wait_outcome(joined.client))
        };
        jobs.finish(
            &first.job,
            JobState::Done,
            Outcome {
                stdout: "ok\n".into(),
                ..Outcome::default()
            },
        );
        assert_eq!(waiter.join().unwrap().unwrap().stdout, "ok\n");
    }

    /// A long command's last client leaving detaches it; a lookup's cancels it. An interrupt
    /// from the only client cancels; from one of two, that client only leaves.
    #[test]
    fn leaving_detaches_long_commands_and_cancels_lookups() {
        let jobs = Jobs::new(8, Timing::default());
        let new = |words: &[&str], long| match jobs.submit(&argv(words), long, None) {
            Ok(Registration::New(ticket)) => ticket,
            other => panic!("{other:?}"),
        };
        let embed = new(&["embed"], key("/a", "embed", false));
        jobs.leave(&embed);
        assert!(!embed.job.token.is_cancelled());
        assert!(embed.job.info().detached);
        let lookup = new(&["search", "x"], None);
        jobs.leave(&lookup);
        assert!(lookup.job.token.is_cancelled());

        let shared = new(&["embed"], key("/b", "embed", false));
        let Ok(Registration::Joined(second)) =
            jobs.submit(&argv(&["embed"]), key("/b", "embed", false), None)
        else {
            panic!("joined");
        };
        jobs.interrupt(&shared);
        assert!(!shared.job.token.is_cancelled());
        assert_eq!(shared.job.info().clients, 1);
        assert_eq!(second.job.wait_outcome(shared.client), None);
        jobs.interrupt(&second);
        assert!(second.job.token.is_cancelled());
    }

    /// Only silent work should trigger cancellation and eventually stop new admissions.
    #[test]
    fn the_watchdog_stalls_then_cancels_silent_jobs_but_not_waiting_ones() {
        let timing = Timing {
            every: Duration::from_secs(3600),
            stall_after: Duration::from_millis(30),
            cancel_after: Duration::from_millis(90),
            end_after_cancel: Duration::from_millis(60),
            model_call_grace: Duration::from_millis(200),
        };
        let jobs = Jobs::new(4, timing);
        let silent = jobs.register(&argv(&["search", "a"])).unwrap();
        let waiting = jobs.register(&argv(&["search", "b"])).unwrap();
        let ticking = jobs.register(&argv(&["search", "c"])).unwrap();
        waiting.set_waiting(WaitsFor::Job(silent.id));
        let before = Duration::from_nanos(1);
        let stalled = silent.status().last_tick + jobs.shared.timing.stall_after;
        jobs.shared.watch_at(stalled - before);
        assert_eq!(silent.state(), JobState::Running);
        ticking.token.tick();
        jobs.shared.watch_at(stalled);
        assert_eq!(silent.state(), JobState::Stalled);
        assert_eq!(waiting.state(), JobState::Waiting);
        assert_eq!(ticking.state(), JobState::Running);
        // A tick brings a stalled job back.
        silent.token.tick();
        jobs.shared.watch_at(stalled);
        assert_eq!(silent.state(), JobState::Running);
        ticking.token.tick();
        let timeout = stalled + jobs.shared.timing.cancel_after;
        jobs.shared.watch_at(timeout - before);
        assert_eq!(silent.state(), JobState::Stalled);
        jobs.shared.watch_at(timeout);
        assert!(silent.token.is_cancelled());
        assert_eq!(silent.state(), JobState::Cancelling);
        assert!(!waiting.token.is_cancelled());
        // The last rung: still not ended after its cancel, the core drains and takes no job.
        assert_eq!(jobs.draining(), None);
        // Cancellation records its own timestamp when the token fires.
        let cancelled = silent.status().cancelled_at.unwrap();
        let stuck = cancelled + jobs.shared.timing.end_after_cancel;
        jobs.shared.watch_at(stuck - before);
        assert_eq!(jobs.draining(), None);
        jobs.shared.watch_at(stuck);
        assert_eq!(jobs.draining(), Some(silent.id));
        assert_eq!(jobs.register(&argv(&["search", "d"])).err(), Some(Busy));
    }

    /// A job inside a model call in the worker gets the model-call grace after its cancel before
    /// it counts as stuck: the worker ends a call that does not stop.
    #[test]
    fn a_job_in_a_model_call_gets_the_worker_its_grace() {
        let timing = Timing {
            every: Duration::from_secs(3600),
            stall_after: Duration::from_secs(3600),
            cancel_after: Duration::from_secs(3600),
            end_after_cancel: Duration::from_millis(30),
            model_call_grace: Duration::from_millis(300),
        };
        let jobs = Jobs::new(4, timing);
        let job = jobs.register(&argv(&["query", "a"])).unwrap();
        let call = job.model_call();
        jobs.cancel(job.id);
        let now = job.status().cancelled_at.unwrap() + Duration::from_millis(60);
        jobs.shared.watch_at(now);
        assert_eq!(jobs.draining(), None);
        drop(call);
        jobs.shared.watch_at(now);
        assert_eq!(jobs.draining(), Some(job.id));
    }

    /// Closing cancels everything but bulk builds and refuses new jobs; the table is settled
    /// once only stuck jobs are left.
    #[test]
    fn closing_lets_bulk_builds_finish() {
        let jobs = Jobs::new(8, Timing::default());
        let reindex = jobs.register(&argv(&["reindex"])).unwrap();
        let cold = jobs.register(&argv(&["search", "x"])).unwrap();
        cold.set_in_bulk(true);
        let embed = jobs.register(&argv(&["embed"])).unwrap();
        let lookup = jobs.register(&argv(&["grep", "y"])).unwrap();
        jobs.close();
        assert!(!reindex.token.is_cancelled() && !cold.token.is_cancelled());
        assert!(embed.token.is_cancelled() && lookup.token.is_cancelled());
        assert_eq!(jobs.register(&argv(&["search", "z"])).err(), Some(Busy));
        for job in [&reindex, &cold, &embed, &lookup] {
            assert!(!jobs.settled());
            jobs.finish(job, JobState::Done, done());
        }
        assert!(jobs.settled());
    }
}
