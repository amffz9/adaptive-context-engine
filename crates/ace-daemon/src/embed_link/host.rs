//! The host's end of the embedding worker: starts it when a job first needs a model, carries the
//! calls of every job over its one pair of pipes, closes it when it has been idle, and starts it
//! again on the next need when it has gone.
//!
//! One thread writes to the worker's input, draining a queue, so nothing that puts a frame (a
//! job, a cancel) ever blocks on the pipe; one thread reads its output and hands each frame to the
//! call it names. The writer also keeps the idle rule: when no model call has run for the idle
//! time (shorter while a GPU session is loaded), it closes the worker's input and the worker
//! exits. The worker's end shows as the end of its output: every call waiting on it fails, and the
//! next call starts a new worker.
//!
//! [`LinkedLoader`] is the job's [`EmbedderLoader`], so the engine is unchanged. A model call is
//! bound to the job's token for its length: cancelling the job sends `terminate` for that call
//! only. When the worker dies during a call (and the job was not cancelled), the call is sent once
//! more to a new worker; when that one dies too, the call fails.

use super::wire::{
    CallId, FromWorker, LeaseId, LoadSpec, SessionInfo, ToWorker, blocked_of, read_frame,
    vectors_of, write_frame,
};
use crate::jobs::Job;
use ace_core::embedding::EmbedDtype;
use ace_core::work::{Interrupt, WorkToken};
use ace_embed::resolve::Blocked;
use ace_embed::{EmbedError, Embedder, EmbedderLoader, EmbedderMetrics, LoadRequest};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

/// A model call failed because the worker ended twice under it.
pub const WORKER_ENDED: &str = "the embedding worker ended during a model call (it was started \
                                again once and ended again)";

/// Starts a worker.
pub trait SpawnWorker: Send + Sync + std::fmt::Debug {
    fn spawn(&self) -> std::io::Result<WorkerPipes>;
}

/// A started worker's pipes.
pub struct WorkerPipes {
    /// The worker's standard input.
    pub input: Box<dyn Write + Send>,
    /// The worker's standard output.
    pub output: Box<dyn Read + Send>,
    /// Waited for once its output ends, so it is reaped.
    pub process: Option<std::process::Child>,
}

impl std::fmt::Debug for WorkerPipes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPipes")
            .field("process", &self.process)
            .finish_non_exhaustive()
    }
}

/// When an idle worker is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkTiming {
    /// No model call for this long: closed (`ACE_DAEMON_IDLE_MS`).
    pub idle: Duration,
    /// The same while a GPU session is loaded (`ACE_DAEMON_GPU_IDLE_MS`).
    pub gpu_idle: Duration,
}

impl Default for LinkTiming {
    fn default() -> Self {
        LinkTiming {
            idle: Duration::from_secs(600),
            gpu_idle: Duration::from_secs(180),
        }
    }
}

/// What the host may want to log about its worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEvent {
    Started { pid: u32 },
    Ended { pid: Option<u32> },
}

pub type OnLinkEvent = dyn Fn(LinkEvent) + Send + Sync;

/// Why a call on a connection did not answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CallError {
    /// The worker ended (or was closed) before answering.
    Gone,
    /// The job was cancelled.
    Cancelled,
    /// The worker answered with an error.
    Failed(EmbedError),
}

/// What reaches a waiting call.
#[derive(Debug)]
enum Reply {
    Frame(FromWorker),
    /// The job was cancelled during a load (the call stops waiting; the worker finishes the load
    /// and the late lease is released).
    Cancelled,
}

/// Model calls in progress and when the last one ended.
#[derive(Debug)]
struct Activity {
    in_flight: usize,
    last_end: Instant,
    gpu: bool,
}

/// One running worker.
struct Connection {
    generation: u64,
    outbox: Sender<ToWorker>,
    pending: Mutex<HashMap<CallId, Sender<Reply>>>,
    alive: AtomicBool,
    activity: Mutex<Activity>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("generation", &self.generation)
            .field("alive", &self.alive)
            .finish_non_exhaustive()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A call's use of a live connection; the idle time counts from when the last one ends.
struct InFlight {
    conn: Arc<Connection>,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut activity = locked(&self.conn.activity);
        activity.in_flight -= 1;
        activity.last_end = Instant::now();
    }
}

/// Ends one call: `terminate` to the worker for a model call; for a load, the waiting call stops
/// waiting.
struct StopCall {
    conn: Arc<Connection>,
    call: CallId,
    terminate: bool,
}

impl Interrupt for StopCall {
    fn interrupt(&self) {
        if self.terminate {
            let _ = self
                .conn
                .outbox
                .send(ToWorker::Terminate { call: self.call });
        } else if let Some(waiting) = locked(&self.conn.pending).get(&self.call) {
            let _ = waiting.send(Reply::Cancelled);
        }
    }
}

/// Removes a call's entry when it stops waiting.
struct Pending<'a> {
    conn: &'a Connection,
    call: CallId,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        locked(&self.conn.pending).remove(&self.call);
    }
}

impl Connection {
    /// A model call begins: `None` once the connection has ended or was closed.
    fn begin(self: &Arc<Self>) -> Option<InFlight> {
        let mut activity = locked(&self.activity);
        if !self.alive.load(Ordering::SeqCst) {
            return None;
        }
        activity.in_flight += 1;
        Some(InFlight {
            conn: Arc::clone(self),
        })
    }

    /// Closes the connection when no model call has run for the idle time; `true` when it did.
    fn close_if_idle(&self, timing: &LinkTiming) -> bool {
        let activity = locked(&self.activity);
        let limit = if activity.gpu {
            timing.gpu_idle
        } else {
            timing.idle
        };
        if activity.in_flight == 0 && activity.last_end.elapsed() >= limit {
            self.alive.store(false, Ordering::SeqCst);
            return true;
        }
        false
    }

    /// The worker ended: every waiting call fails.
    fn ended(&self) {
        self.alive.store(false, Ordering::SeqCst);
        locked(&self.pending).clear();
    }

    /// Hands a frame to the call it names; a lease nobody waits for any more is released.
    fn route(&self, frame: FromWorker) {
        let Some(call) = frame.call() else {
            return;
        };
        let pending = locked(&self.pending);
        match pending.get(&call) {
            Some(waiting) => {
                let _ = waiting.send(Reply::Frame(frame));
            }
            None => {
                if let FromWorker::Loaded { lease, .. } = frame {
                    let _ = self.outbox.send(ToWorker::Release { lease });
                }
            }
        }
    }

    /// Sends the request `make` builds for a new call id and waits for `answer` to take a frame
    /// as the final one. While it waits the call is bound to `token`: a cancel sends `terminate`
    /// (`terminate`), or stops the wait (a load).
    fn call<T>(
        self: &Arc<Self>,
        call: CallId,
        make: impl FnOnce(CallId) -> ToWorker,
        token: Option<&WorkToken>,
        terminate: bool,
        mut answer: impl FnMut(FromWorker) -> Option<Result<T, CallError>>,
    ) -> Result<T, CallError> {
        if token.is_some_and(WorkToken::is_cancelled) {
            return Err(CallError::Cancelled);
        }
        let (reply, replies) = channel();
        {
            let mut pending = locked(&self.pending);
            if !self.alive.load(Ordering::SeqCst) {
                return Err(CallError::Gone);
            }
            pending.insert(call, reply);
        }
        let _pending = Pending { conn: self, call };
        if self.outbox.send(make(call)).is_err() {
            return Err(CallError::Gone);
        }
        // Registered after the request is queued: a cancel in between fires at once, and its
        // `terminate` follows the request on the pipe.
        let _registration = token.map(|token| {
            token.register(Arc::new(StopCall {
                conn: Arc::clone(self),
                call,
                terminate,
            }))
        });
        wait(&replies, &mut answer)
    }
}

fn wait<T>(
    replies: &Receiver<Reply>,
    answer: &mut impl FnMut(FromWorker) -> Option<Result<T, CallError>>,
) -> Result<T, CallError> {
    loop {
        match replies.recv() {
            Ok(Reply::Frame(frame)) => {
                if let Some(result) = answer(frame) {
                    return result;
                }
            }
            Ok(Reply::Cancelled) => return Err(CallError::Cancelled),
            // The reader dropped every waiting call: the worker ended.
            Err(_) => return Err(CallError::Gone),
        }
    }
}

/// Writes queued requests; closes the worker's input when the connection ends or is idle.
fn write_loop(
    conn: &Connection,
    mut input: Box<dyn Write + Send>,
    queue: &Receiver<ToWorker>,
    timing: LinkTiming,
) {
    let tick = (timing.idle.min(timing.gpu_idle) / 4)
        .clamp(Duration::from_millis(10), Duration::from_secs(1));
    loop {
        match queue.recv_timeout(tick) {
            Ok(request) => {
                if write_frame(input.as_mut(), &request).is_err() {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if !conn.alive.load(Ordering::SeqCst) || conn.close_if_idle(&timing) {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // Dropping the input ends the worker's input: it exits.
}

/// Reads frames until the worker's output ends, then fails the waiting calls and reaps it.
fn read_loop(
    conn: &Connection,
    mut output: Box<dyn Read + Send>,
    process: Option<std::process::Child>,
    on_event: Option<&OnLinkEvent>,
) {
    let mut pid = None;
    while let Ok(Some(frame)) = read_frame::<FromWorker>(output.as_mut()) {
        match frame {
            FromWorker::Ready { pid: started } => {
                pid = Some(started);
                if let Some(on_event) = on_event {
                    on_event(LinkEvent::Started { pid: started });
                }
            }
            frame => conn.route(frame),
        }
    }
    conn.ended();
    if let Some(mut child) = process {
        let _ = child.wait();
    }
    if let Some(on_event) = on_event {
        on_event(LinkEvent::Ended { pid });
    }
}

/// The host's link to its embedding worker.
pub struct WorkerLink {
    spawner: Arc<dyn SpawnWorker>,
    timing: LinkTiming,
    on_event: Option<Arc<OnLinkEvent>>,
    current: Mutex<Option<Arc<Connection>>>,
    generations: AtomicU64,
    next_call: AtomicU64,
    loads: AtomicU64,
    starts: AtomicU64,
}

impl std::fmt::Debug for WorkerLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerLink")
            .field("spawner", &self.spawner)
            .field("timing", &self.timing)
            .field("loads", &self.loads)
            .field("starts", &self.starts)
            .finish_non_exhaustive()
    }
}

impl Drop for WorkerLink {
    /// The host is done with its worker: the writer closes its input at its next look.
    fn drop(&mut self) {
        if let Some(conn) = locked(&self.current).take() {
            conn.alive.store(false, Ordering::SeqCst);
        }
    }
}

/// A lease held on one worker.
#[derive(Debug, Clone)]
struct Held {
    generation: u64,
    lease: LeaseId,
    conn: Weak<Connection>,
}

impl WorkerLink {
    pub fn new(
        spawner: Arc<dyn SpawnWorker>,
        timing: LinkTiming,
        on_event: Option<Arc<OnLinkEvent>>,
    ) -> WorkerLink {
        WorkerLink {
            spawner,
            timing,
            on_event,
            current: Mutex::new(None),
            generations: AtomicU64::new(0),
            next_call: AtomicU64::new(1),
            loads: AtomicU64::new(0),
            starts: AtomicU64::new(0),
        }
    }

    /// Models the worker loaded for this host's requests.
    pub fn loads(&self) -> u64 {
        self.loads.load(Ordering::Relaxed)
    }

    /// Workers started so far.
    pub fn starts(&self) -> u64 {
        self.starts.load(Ordering::Relaxed)
    }

    /// Whether a worker runs now.
    pub fn running(&self) -> bool {
        locked(&self.current)
            .as_ref()
            .is_some_and(|conn| conn.alive.load(Ordering::SeqCst))
    }

    fn start(&self) -> std::io::Result<Arc<Connection>> {
        let pipes = self.spawner.spawn()?;
        self.starts.fetch_add(1, Ordering::Relaxed);
        let (outbox, queue) = channel();
        let conn = Arc::new(Connection {
            generation: self.generations.fetch_add(1, Ordering::Relaxed) + 1,
            outbox,
            pending: Mutex::default(),
            alive: AtomicBool::new(true),
            activity: Mutex::new(Activity {
                in_flight: 0,
                last_end: Instant::now(),
                gpu: false,
            }),
        });
        let timing = self.timing;
        let input = pipes.input;
        let writer = Arc::clone(&conn);
        std::thread::spawn(move || write_loop(&writer, input, &queue, timing));
        let reader = Arc::clone(&conn);
        let on_event = self.on_event.clone();
        let (output, process) = (pipes.output, pipes.process);
        std::thread::spawn(move || read_loop(&reader, output, process, on_event.as_deref()));
        Ok(conn)
    }

    /// A model call's hold on the live worker, started when none runs.
    fn connection(&self) -> Result<InFlight, EmbedError> {
        let mut current = locked(&self.current);
        if let Some(flight) = current.as_ref().and_then(Connection::begin) {
            return Ok(flight);
        }
        let conn = self.start().map_err(|error| {
            EmbedError::Runtime(format!(
                "the embedding worker could not be started: {error}"
            ))
        })?;
        *current = Some(Arc::clone(&conn));
        conn.begin()
            .ok_or_else(|| EmbedError::Runtime(WORKER_ENDED.to_string()))
    }

    fn next_call(&self) -> CallId {
        self.next_call.fetch_add(1, Ordering::Relaxed)
    }

    /// Leases the session for `spec` on the worker of `flight`.
    fn load_on(
        &self,
        flight: &InFlight,
        spec: &LoadSpec,
        token: &WorkToken,
        on_download: Option<&dyn Fn(&str)>,
        blocked: &mut Vec<Blocked>,
    ) -> Result<(LeaseId, SessionInfo), CallError> {
        let loaded = flight.conn.call(
            self.next_call(),
            |call| ToWorker::Load {
                call,
                spec: spec.clone(),
            },
            Some(token),
            false,
            |frame| match frame {
                FromWorker::Stderr { text, .. } => {
                    if let Some(on_download) = on_download {
                        on_download(&text);
                    }
                    None
                }
                FromWorker::Blocked {
                    operation,
                    path,
                    error,
                    ..
                } => {
                    blocked.push(blocked_of(&operation, path, error));
                    None
                }
                FromWorker::Loaded { lease, session, .. } => Some(Ok((lease, session))),
                FromWorker::Failed { error, .. } => Some(Err(CallError::Failed(error.into()))),
                _ => None,
            },
        )?;
        if loaded.1.fresh {
            self.loads.fetch_add(1, Ordering::Relaxed);
        }
        if loaded.1.gpu {
            locked(&flight.conn.activity).gpu = true;
        }
        Ok(loaded)
    }

    /// Asks a running worker to drop the idle sessions under `directory`; starts none.
    pub fn forget_under(&self, directory: &Path) {
        let Some(conn) = locked(&self.current).clone() else {
            return;
        };
        let _ = conn.call(
            self.next_call(),
            |call| ToWorker::Forget {
                call,
                directory: directory.to_path_buf(),
            },
            None,
            false,
            |frame| matches!(frame, FromWorker::Done { .. }).then_some(Ok(())),
        );
    }

    fn release(held: &Held) {
        if let Some(conn) = held.conn.upgrade()
            && conn.alive.load(Ordering::SeqCst)
        {
            let _ = conn.outbox.send(ToWorker::Release { lease: held.lease });
        }
    }
}

/// A job's loader when its core has a worker: sessions leased from the worker.
#[derive(Debug)]
pub struct LinkedLoader {
    link: Arc<WorkerLink>,
    job: Arc<Job>,
}

impl LinkedLoader {
    pub fn new(link: Arc<WorkerLink>, job: Arc<Job>) -> LinkedLoader {
        LinkedLoader { link, job }
    }
}

impl EmbedderLoader for LinkedLoader {
    fn load(&self, request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
        let spec = LoadSpec::of(request);
        let token = &self.job.token;
        for _ in 0..2 {
            token.check().map_err(|_| EmbedError::Cancelled)?;
            // `loading` until the worker answers: started, loaded or found loaded.
            self.job.set_loading();
            let mut blocked = Vec::new();
            let result = self.link.connection().map(|flight| {
                let loaded =
                    self.link
                        .load_on(&flight, &spec, token, request.on_download, &mut blocked);
                (flight.conn.generation, Arc::downgrade(&flight.conn), loaded)
            });
            self.job.set_running();
            let (generation, conn, loaded) = result?;
            let report = |blocked: Vec<Blocked>| {
                if let Some(on_blocked) = request.on_blocked {
                    blocked.iter().for_each(on_blocked);
                }
            };
            match loaded {
                Ok((lease, info)) => {
                    report(blocked);
                    return Ok(Box::new(LinkedEmbedder {
                        link: Arc::clone(&self.link),
                        job: Arc::clone(&self.job),
                        spec,
                        dtype: info.dtype(),
                        metrics: info.metrics.into(),
                        info,
                        held: Some(Held {
                            generation,
                            lease,
                            conn,
                        }),
                    }));
                }
                Err(CallError::Failed(error)) => {
                    report(blocked);
                    return Err(error);
                }
                Err(CallError::Cancelled) => return Err(EmbedError::Cancelled),
                Err(CallError::Gone) if token.is_cancelled() => return Err(EmbedError::Cancelled),
                Err(CallError::Gone) => {}
            }
        }
        Err(EmbedError::Runtime(WORKER_ENDED.to_string()))
    }
}

/// A session leased from the worker, lent to one command.
struct LinkedEmbedder {
    link: Arc<WorkerLink>,
    job: Arc<Job>,
    /// What to load again on a new worker.
    spec: LoadSpec,
    info: SessionInfo,
    dtype: EmbedDtype,
    held: Option<Held>,
    metrics: EmbedderMetrics,
}

impl Drop for LinkedEmbedder {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            WorkerLink::release(&held);
        }
    }
}

impl LinkedEmbedder {
    /// The lease on the worker of `flight`, leasing again when the worker is a new one.
    fn lease_on(&mut self, flight: &InFlight) -> Result<LeaseId, CallError> {
        if let Some(held) = &self.held
            && held.generation == flight.conn.generation
        {
            return Ok(held.lease);
        }
        self.job.set_loading();
        let loaded = self
            .link
            .load_on(flight, &self.spec, &self.job.token, None, &mut Vec::new());
        self.job.set_running();
        let (lease, _) = loaded?;
        self.held = Some(Held {
            generation: flight.conn.generation,
            lease,
            conn: Arc::downgrade(&flight.conn),
        });
        Ok(lease)
    }

    /// One model call, sent once more to a new worker when the worker ends under it.
    fn run(
        &mut self,
        request: impl Fn(CallId, LeaseId) -> ToWorker,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        let job = Arc::clone(&self.job);
        let _in_call = job.model_call();
        let token = job.token.clone();
        for _ in 0..2 {
            token.check().map_err(|_| EmbedError::Cancelled)?;
            let flight = self.link.connection()?;
            let result = self.lease_on(&flight).and_then(|lease| {
                flight.conn.call(
                    self.link.next_call(),
                    |call| request(call, lease),
                    Some(&token),
                    true,
                    |frame| match frame {
                        FromWorker::Vectors {
                            vectors, metrics, ..
                        } => Some(Ok((vectors_of(vectors), metrics))),
                        FromWorker::Failed { error, .. } => {
                            Some(Err(CallError::Failed(error.into())))
                        }
                        _ => None,
                    },
                )
            });
            match result {
                Ok((vectors, metrics)) => {
                    self.metrics = metrics.into();
                    return Ok(vectors);
                }
                Err(CallError::Failed(error)) => return Err(error),
                Err(CallError::Cancelled) => return Err(EmbedError::Cancelled),
                Err(CallError::Gone) => {
                    self.held = None;
                    if token.is_cancelled() {
                        return Err(EmbedError::Cancelled);
                    }
                }
            }
        }
        Err(EmbedError::Runtime(WORKER_ENDED.to_string()))
    }
}

impl Embedder for LinkedEmbedder {
    fn model(&self) -> &str {
        &self.info.model
    }

    fn dimension(&self) -> usize {
        self.info.dimension
    }

    fn max_chars(&self) -> usize {
        self.info.max_chars
    }

    fn dtype(&self) -> EmbedDtype {
        self.dtype
    }

    fn metrics(&self) -> EmbedderMetrics {
        self.metrics
    }

    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.run(|call, lease| ToWorker::EmbedDocuments {
            call,
            lease,
            texts: texts.to_vec(),
        })
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let mut vectors = self.run(|call, lease| ToWorker::EmbedQuery {
            call,
            lease,
            text: text.to_string(),
        })?;
        vectors
            .pop()
            .ok_or_else(|| EmbedError::Runtime("the embedding worker sent no vector".into()))
    }

    /// Calls are bound to the job's token already.
    fn bind(&mut self, _token: Option<&WorkToken>) {}
}
