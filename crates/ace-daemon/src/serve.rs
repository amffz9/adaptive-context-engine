//! The socket adapter: turns one connection's request into a job of the core and the job into
//! [`DaemonFrame`]s, through the same [`adapter::answer`] as `ace mcp`.
//!
//! A connection's thread reads the opening (within the silence limit; a loopback connection
//! whose opening lacks the daemon's token is dropped unanswered), then:
//!
//! - `run`: registers the job; a new or joined job is announced with `accepted`, and the client
//!   confirms with `ok` (a client gone before that cancels a new job, and leaves a joined one).
//!   Then the job runs on this thread while a watcher thread reads the connection: `cancel` is an
//!   interrupt, end-of-file means the client is gone (a lookup is cancelled, a long command runs
//!   on detached). The job's stderr lines go out as `stderr` frames as they are written, lines it
//!   does not print as `progress` frames; the ticker adds `progress` or `alive` every second.
//!   Last: what is left of the stderr, then the outcome (`cancelled` when someone else cancelled
//!   the job, `failed(draining)` for a lookup the daemon's exit cancelled).
//! - `status`, `jobs`, `cancel`: one `report`.
//!
//! Every frame goes through the connection's [`Outbox`], so a client that stops reading costs
//! only its own connection.

use crate::Core;
use crate::adapter::{self, Begin, Registered, Route};
use crate::jobs::{Job, JobId, JobInfo, JobKind, JobLine, JobState, Ticket, WaitsFor};
use crate::protocol::{
    CancelRequest, ClientFrame, ClientRequest, DaemonFrame, DaemonStatus, FailedCount, JobRow,
    Opening, Reason, RepoRow, Report, RunRequest, STDOUT_PART, Served,
};
use crate::runner::{Outcome, Request};
use crate::transport::{Carrier, Outbox, OutboxTiming, ReceiveError, SILENCE, Stream, Urgency};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// How the adapter waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServeSettings {
    /// For the opening and for `ok`.
    pub silence: Duration,
    pub outbox: OutboxTiming,
    /// Open connections before more are closed at once.
    pub max_connections: usize,
}

impl Default for ServeSettings {
    fn default() -> Self {
        ServeSettings {
            silence: SILENCE,
            outbox: OutboxTiming::default(),
            max_connections: 64,
        }
    }
}

/// Who a job was cancelled by, as `cancelled` frames name it.
pub const BY_CANCEL: &str = "ace daemon cancel";
pub const BY_STOP: &str = "ace daemon stop";
pub const BY_WATCHDOG: &str = "the watchdog";

/// A client following a job: what the ticker needs.
#[derive(Debug)]
struct Following {
    job: Arc<Job>,
    outbox: Arc<Outbox>,
    last_progress: Mutex<Option<crate::jobs::Progress>>,
}

/// The socket adapter of one daemon.
#[derive(Debug)]
pub struct Server {
    core: Arc<Core>,
    /// What a loopback connection's opening must carry.
    token: String,
    settings: ServeSettings,
    pid: u32,
    build: String,
    following: Mutex<Vec<Weak<Following>>>,
    connections: AtomicUsize,
    last_activity: Mutex<Instant>,
    /// The daemon is exiting: new requests are refused with `draining`.
    stopping: AtomicBool,
    cancelled_by: Mutex<HashMap<JobId, &'static str>>,
    failed: Mutex<BTreeMap<&'static str, u64>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A connection's count in the server, released when dropped.
struct Counted<'a>(&'a Server);

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
        self.0.touch();
    }
}

impl Server {
    pub fn new(
        core: Arc<Core>,
        token: String,
        settings: ServeSettings,
        build: String,
    ) -> Arc<Server> {
        Arc::new(Server {
            core,
            token,
            settings,
            pid: std::process::id(),
            build,
            following: Mutex::default(),
            connections: AtomicUsize::new(0),
            last_activity: Mutex::new(Instant::now()),
            stopping: AtomicBool::new(false),
            cancelled_by: Mutex::default(),
            failed: Mutex::default(),
        })
    }

    pub fn core(&self) -> &Arc<Core> {
        &self.core
    }

    fn touch(&self) {
        *lock(&self.last_activity) = Instant::now();
    }

    /// Since when nothing has happened: no connection open and no job running. `None` while
    /// something is.
    pub fn idle_since(&self) -> Option<Instant> {
        if self.connections.load(Ordering::SeqCst) > 0 || !self.core.jobs(false).is_empty() {
            self.touch();
            return None;
        }
        Some(*lock(&self.last_activity))
    }

    /// Open connections.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The daemon is exiting: later requests are answered `failed(draining)`.
    pub fn stop_accepting(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// Cancels every running job on behalf of `ace daemon stop --now`.
    pub fn cancel_all_for_stop(&self) {
        {
            let mut by = lock(&self.cancelled_by);
            for job in self.core.jobs(false) {
                by.entry(job.id).or_insert(BY_STOP);
            }
        }
        self.core.cancel_all();
    }

    /// Notes that the daemon's exit cancels `jobs` (all but bulk builds).
    pub fn note_stop_cancels(&self) {
        let mut by = lock(&self.cancelled_by);
        for job in self.core.jobs(false) {
            by.entry(job.id).or_insert(BY_STOP);
        }
    }

    /// One heartbeat: every followed job's client gets `progress` when the job has moved since
    /// the last one, `alive` otherwise. Never blocks.
    pub fn heartbeat(&self) {
        let following: Vec<Arc<Following>> = {
            let mut list = lock(&self.following);
            list.retain(|weak| weak.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        for client in following {
            let progress = client.job.progress();
            let mut last = lock(&client.last_progress);
            match progress {
                Some(now) if *last != Some(now) => {
                    *last = Some(now);
                    client.outbox.put(
                        &DaemonFrame::Progress {
                            done: Some(now.done),
                            total: Some(now.total),
                            text: now.to_string(),
                        },
                        Urgency::Replaceable,
                    );
                }
                _ => {
                    client.outbox.put(&DaemonFrame::Alive, Urgency::Droppable);
                }
            }
        }
    }

    fn count_failed(&self, reason: Reason) {
        *lock(&self.failed).entry(reason.as_str()).or_default() += 1;
    }

    /// Serves one connection to its end (on the caller's thread).
    pub fn handle(&self, stream: Stream) {
        self.connections.fetch_add(1, Ordering::SeqCst);
        self.touch();
        let _counted = Counted(self);
        let stream = Arc::new(stream);
        if self.connections() > self.settings.max_connections {
            stream.close();
            return;
        }
        let outbox = Arc::new(Outbox::new(Arc::clone(&stream), self.settings.outbox));
        let opening = match stream.receive::<Opening>(Some(self.settings.silence)) {
            Ok(Some(opening)) => opening,
            Err(ReceiveError::Malformed(detail)) if stream.carrier() == Carrier::Unix => {
                self.count_failed(Reason::BadRequest);
                outbox.put(
                    &DaemonFrame::Failed {
                        reason: Reason::BadRequest,
                        detail,
                    },
                    Urgency::Kept,
                );
                outbox.finish();
                return;
            }
            _ => {
                outbox.close();
                return;
            }
        };
        if stream.carrier() == Carrier::Tcp && opening.token.as_deref() != Some(&self.token) {
            outbox.close();
            return;
        }
        match opening.request {
            ClientRequest::Run(run) => self.run(&stream, &outbox, run),
            ClientRequest::Status => {
                outbox.put(
                    &DaemonFrame::Report(Report::Status(self.status())),
                    Urgency::Kept,
                );
            }
            ClientRequest::Jobs { all } => {
                let jobs = self
                    .core
                    .jobs(all)
                    .iter()
                    .map(|info| self.row(info))
                    .collect();
                outbox.put(&DaemonFrame::Report(Report::Jobs { jobs }), Urgency::Kept);
            }
            ClientRequest::Cancel(target) => {
                outbox.put(&DaemonFrame::Report(self.cancel(&target)), Urgency::Kept);
            }
        }
        outbox.finish();
    }

    /// `ace daemon cancel`.
    fn cancel(&self, target: &CancelRequest) -> Report {
        let ids: Vec<JobId> = match target {
            CancelRequest::Job { job } => vec![*job],
            CancelRequest::All => self.core.jobs(false).iter().map(|job| job.id).collect(),
        };
        let mut cancelled = Vec::new();
        let mut missing = Vec::new();
        for id in ids {
            lock(&self.cancelled_by).entry(id).or_insert(BY_CANCEL);
            if self.core.cancel(id) {
                cancelled.push(id);
            } else {
                lock(&self.cancelled_by).remove(&id);
                missing.push(id);
            }
        }
        Report::Cancel { cancelled, missing }
    }

    fn status(&self) -> DaemonStatus {
        let report = self.core.report();
        DaemonStatus {
            pid: self.pid,
            build: self.build.clone(),
            jobs_running: self.core.jobs(false).len(),
            served: report
                .served
                .iter()
                .map(|(kind, state, count)| Served {
                    kind: kind.as_str().to_string(),
                    state: (*state).to_string(),
                    count: *count,
                })
                .collect(),
            hybrid_served: report.hybrid,
            model_loads: report.model_loads,
            repos: self
                .core
                .repos()
                .into_iter()
                .map(|repo| RepoRow {
                    index: repo.db_path,
                    idle: repo.idle,
                    lent: repo.out,
                    matrix_rows: repo.matrix_rows,
                })
                .collect(),
            memory_total: report.memory.total,
            memory_allotted: report.memory.allotted,
            repos_opened: report.repos.repos_opened,
            repos_released_idle: report.repos.idle_releases,
            connections_opened: report.repos.connections_opened,
            failed: lock(&self.failed)
                .iter()
                .map(|(reason, count)| FailedCount {
                    reason: (*reason).to_string(),
                    count: *count,
                })
                .collect(),
        }
    }

    fn row(&self, info: &JobInfo) -> JobRow {
        let bulk = self
            .core
            .job(info.id)
            .is_some_and(|job| job.is_bulk_build());
        JobRow {
            id: info.id,
            kind: info.kind.as_str().to_string(),
            command: info.argv.first().cloned().unwrap_or_default(),
            argv: info.argv.clone(),
            state: state_name(info.state).to_string(),
            progress: info.progress.map(|progress| progress.to_string()),
            done: info.progress.map(|progress| progress.done),
            total: info.progress.map(|progress| progress.total),
            waits_for: info.waits_for.as_ref().map(|waits| match waits {
                WaitsFor::Job(id) => format!("job {id}"),
                WaitsFor::Process { pid, command } => match (pid, command) {
                    (Some(pid), Some(command)) => {
                        format!("another process (pid {pid}, {command})")
                    }
                    (Some(pid), None) => format!("another process (pid {pid})"),
                    _ => "another process".to_string(),
                },
            }),
            root: info.root.clone(),
            clients: info.clients,
            detached: info.detached,
            bulk,
        }
    }

    /// A `run` request.
    fn run(&self, stream: &Arc<Stream>, outbox: &Arc<Outbox>, run: RunRequest) {
        if self.is_stopping() || self.core.draining().is_some() {
            self.count_failed(Reason::Draining);
            outbox.put(
                &DaemonFrame::Failed {
                    reason: Reason::Draining,
                    detail: "the daemon is exiting".to_string(),
                },
                Urgency::Kept,
            );
            return;
        }
        let relay = Arc::new(Relay::new(Arc::clone(outbox)));
        let request = Request {
            argv: run.argv,
            cwd: run.cwd,
            vars: run.env,
            on_stderr: Some(Relay::listener(&relay)),
        };
        let watch = Arc::new(Watch::default());
        let mut held: Option<(Ticket, Registered, Arc<Following>)> = None;
        let answer = adapter::answer(&self.core, &request, |ticket, registered| {
            outbox.put(
                &DaemonFrame::Accepted {
                    job: ticket.job.id,
                    joined: registered == Registered::Joined,
                },
                Urgency::Kept,
            );
            relay.open();
            let begin = match stream.receive::<ClientFrame>(Some(self.settings.silence)) {
                Ok(Some(ClientFrame::Ok)) => Begin::Follow,
                Ok(Some(ClientFrame::Cancel)) => Begin::Interrupt,
                _ if registered == Registered::Joined => Begin::Leave,
                _ => Begin::Interrupt,
            };
            if begin == Begin::Follow {
                let following = Arc::new(Following {
                    job: Arc::clone(&ticket.job),
                    outbox: Arc::clone(outbox),
                    last_progress: Mutex::new(ticket.job.progress()),
                });
                lock(&self.following).push(Arc::downgrade(&following));
                spawn_watcher(
                    Arc::clone(&self.core),
                    ticket.clone(),
                    Arc::clone(stream),
                    Arc::clone(&watch),
                );
                held = Some((ticket.clone(), registered, following));
            }
            begin
        });
        watch.done.store(true, Ordering::SeqCst);
        let Some(outcome) = answer.outcome else {
            let reason = if self.is_stopping() || self.core.draining().is_some() {
                Reason::Draining
            } else {
                Reason::Busy
            };
            self.count_failed(reason);
            outbox.put(
                &DaemonFrame::Failed {
                    reason,
                    detail: format!("{} jobs are running", self.core.jobs(false).len()),
                },
                Urgency::Kept,
            );
            return;
        };
        if answer.route == Route::Refused || held.is_none() {
            send_outcome(outbox, &outcome, &relay, true, false);
            return;
        }
        let Some((ticket, registered, following)) = held else {
            return;
        };
        // No heartbeat after the final frame.
        drop(following);
        let job = &ticket.job;
        let by = lock(&self.cancelled_by).remove(&job.id);
        if job.state() == JobState::Cancelled && !watch.interrupted.load(Ordering::SeqCst) {
            self.send_cancelled(outbox, job, by.unwrap_or(BY_WATCHDOG));
            return;
        }
        let own = registered == Registered::New;
        send_outcome(outbox, &outcome, &relay, own, job.answered_hybrid());
    }

    /// The end of a job someone other than its client cancelled: `failed(draining)` for a lookup
    /// the daemon's exit cancelled (its client runs it one-shot), `cancelled` otherwise.
    fn send_cancelled(&self, outbox: &Outbox, job: &Job, by: &'static str) {
        if by == BY_STOP && job.kind == JobKind::Lookup {
            self.count_failed(Reason::Draining);
            outbox.put(
                &DaemonFrame::Failed {
                    reason: Reason::Draining,
                    detail: "the daemon is exiting".to_string(),
                },
                Urgency::Kept,
            );
        } else {
            outbox.put(
                &DaemonFrame::Cancelled {
                    job: job.id,
                    by: by.to_string(),
                },
                Urgency::Kept,
            );
        }
    }
}

/// `running`, `waiting`, ...
pub fn state_name(state: JobState) -> &'static str {
    match state {
        JobState::Running => "running",
        JobState::Waiting => "waiting",
        JobState::Loading => "loading",
        JobState::Stalled => "stalled",
        JobState::Cancelling => "cancelling",
        JobState::Done => "done",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
    }
}

/// What the watcher of a followed job saw.
#[derive(Debug, Default)]
struct Watch {
    /// The job has been answered: the connection's end means nothing any more.
    done: AtomicBool,
    /// The client sent `cancel`.
    interrupted: AtomicBool,
}

/// Reads a following client's connection: `cancel` interrupts the job, the end of the connection
/// (or anything unreadable) means the client is gone.
fn spawn_watcher(core: Arc<Core>, ticket: Ticket, stream: Arc<Stream>, watch: Arc<Watch>) {
    std::thread::spawn(move || {
        loop {
            match stream.receive::<ClientFrame>(None) {
                Ok(Some(ClientFrame::Cancel)) => {
                    if !watch.done.load(Ordering::SeqCst) {
                        watch.interrupted.store(true, Ordering::SeqCst);
                        core.interrupt(&ticket);
                    }
                    return;
                }
                Ok(Some(ClientFrame::Ok)) => {}
                _ => {
                    if !watch.done.load(Ordering::SeqCst) {
                        core.leave(&ticket);
                    }
                    return;
                }
            }
        }
    });
}

/// The end of a request: the stderr this client has not heard yet (only for the job's own
/// client, `own`, or a refusal), the stdout in parts when it is larger than one frame, the
/// outcome (`hybrid`: see [`DaemonFrame::Outcome`]).
fn send_outcome(outbox: &Outbox, outcome: &Outcome, relay: &Relay, own: bool, hybrid: bool) {
    if own {
        let heard = relay.printed();
        let rest = outcome
            .stderr
            .strip_prefix(heard.as_str())
            .unwrap_or(&outcome.stderr);
        if !rest.is_empty() {
            outbox.put(
                &DaemonFrame::Stderr {
                    text: rest.to_string(),
                },
                Urgency::Kept,
            );
        }
    }
    let parts = split_stdout(&outcome.stdout);
    let count = u32::try_from(parts.len()).unwrap_or(u32::MAX);
    let last = if parts.len() > 1 {
        for (part, text) in parts.iter().enumerate() {
            outbox.put(
                &DaemonFrame::Stdout {
                    part: u32::try_from(part).unwrap_or(u32::MAX),
                    text: (*text).to_string(),
                },
                Urgency::Kept,
            );
        }
        String::new()
    } else {
        outcome.stdout.clone()
    };
    outbox.put(
        &DaemonFrame::Outcome {
            stdout: last,
            code: outcome.code,
            parts: if count > 1 { count } else { 0 },
            hybrid,
        },
        Urgency::Kept,
    );
}

/// `text` in pieces of at most [`STDOUT_PART`] bytes, cut at character boundaries.
pub fn split_stdout(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.len() > STDOUT_PART {
        let mut cut = STDOUT_PART;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, tail) = rest.split_at(cut);
        parts.push(head);
        rest = tail;
    }
    parts.push(rest);
    parts
}

/// A client's lines, held back until its `accepted` is out, then sent as they come: printed
/// lines as `stderr`, the rest as `progress`. It remembers the printed text it sent.
#[derive(Debug)]
struct Relay {
    outbox: Arc<Outbox>,
    state: Mutex<RelayState>,
}

#[derive(Debug, Default)]
struct RelayState {
    open: bool,
    pending: Vec<(String, bool)>,
    printed: String,
}

impl Relay {
    fn new(outbox: Arc<Outbox>) -> Relay {
        Relay {
            outbox,
            state: Mutex::default(),
        }
    }

    fn send(&self, text: &str, printed: bool) {
        if printed {
            self.outbox.put(
                &DaemonFrame::Stderr {
                    text: format!("{text}\n"),
                },
                Urgency::Kept,
            );
        } else {
            self.outbox.put(
                &DaemonFrame::Progress {
                    done: None,
                    total: None,
                    text: text.to_string(),
                },
                Urgency::Replaceable,
            );
        }
    }

    fn listener(relay: &Arc<Relay>) -> crate::jobs::StderrListener {
        let relay = Arc::clone(relay);
        Arc::new(move |line: JobLine<'_>| {
            let mut state = lock(&relay.state);
            if line.printed {
                state.printed.push_str(line.text);
                state.printed.push('\n');
            }
            if state.open {
                relay.send(line.text, line.printed);
            } else {
                state.pending.push((line.text.to_string(), line.printed));
            }
        })
    }

    /// Sends what was held back; later lines go out at once.
    fn open(&self) {
        let mut state = lock(&self.state);
        for (text, printed) in std::mem::take(&mut state.pending) {
            self.send(&text, printed);
        }
        state.open = true;
    }

    fn printed(&self) -> String {
        lock(&self.state).printed.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdout_larger_than_a_frame_is_cut_at_character_boundaries() {
        let text = format!("{}é{}", "a".repeat(STDOUT_PART - 1), "b".repeat(10));
        let parts = split_stdout(&text);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].len(), STDOUT_PART - 1);
        assert_eq!(parts.concat(), text);
        assert_eq!(split_stdout("small"), ["small"]);
        assert_eq!(split_stdout(""), [""]);
    }
}
