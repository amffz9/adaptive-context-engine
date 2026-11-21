//! The embedding worker (`ace daemon worker`): a [`SessionPool`] served over the worker's standard
//! input and output.
//!
//! The main thread reads requests; each load or model call runs on a thread of its own, so a
//! `terminate` is read while the call it names runs. Each model call gets a token of its own,
//! registered when the request is read and dropped with the call, so a `terminate` for a call that
//! has ended reaches nothing but that call's spent token. The worker exits at the end of its input (its host
//! closed the pipe or died), after letting calls in progress finish for a few seconds, and ends
//! itself when a model call has not stopped some seconds after its `terminate`, or when a load
//! runs too long: a process can end itself cleanly, a thread cannot be killed.

use super::wire::{
    CallId, FromWorker, LeaseId, LoadSpec, SessionInfo, ToWorker, blocked_frame, read_frame,
    vector_bits, write_frame,
};
use crate::session_pool::{Lease, SessionPool};
use ace_core::work::WorkToken;
use ace_embed::{EmbedError, Embedder, EmbedderMetrics};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The worker's own rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerSettings {
    /// A model call still running this long after its `terminate` ends the worker.
    pub stop_grace: Duration,
    /// A load running this long ends the worker.
    pub load_limit: Duration,
    /// At the end of input, calls in progress get this long to finish.
    pub finish_on_close: Duration,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        WorkerSettings {
            stop_grace: Duration::from_secs(10),
            load_limit: Duration::from_secs(600),
            finish_on_close: Duration::from_secs(5),
        }
    }
}

/// Why a worker ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerExit {
    /// Its input ended.
    InputClosed,
    /// A model call did not stop after its `terminate`.
    CallWouldNotStop,
    /// A load ran over its limit.
    LoadTooLong,
}

impl WorkerExit {
    /// The line the worker writes to its stderr before it ends itself.
    pub fn describe(self, settings: &WorkerSettings) -> String {
        match self {
            WorkerExit::InputClosed => "[ace] worker: input closed".to_string(),
            WorkerExit::CallWouldNotStop => format!(
                "[ace] worker: a model call did not stop {} s after it was terminated; exiting",
                settings.stop_grace.as_secs()
            ),
            WorkerExit::LoadTooLong => format!(
                "[ace] worker: a model load ran over {} s; exiting",
                settings.load_limit.as_secs()
            ),
        }
    }
}

/// Ends the worker by its own rule. Its output is closed first; the production worker then ends
/// its process.
pub type OnFatal = dyn Fn(WorkerExit) + Send + Sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallKind {
    Load,
    Model,
}

/// A load or model call in progress.
#[derive(Debug)]
struct LiveCall {
    kind: CallKind,
    started: Instant,
    token: WorkToken,
    terminated_at: Option<Instant>,
}

struct Worker {
    pool: Arc<SessionPool>,
    output: Mutex<Option<Box<dyn Write + Send>>>,
    calls: Mutex<HashMap<CallId, LiveCall>>,
    /// Signalled when a call ends.
    call_ended: Condvar,
    leases: Mutex<HashMap<LeaseId, Arc<Lease>>>,
    next_lease: AtomicU64,
    settings: WorkerSettings,
    ended: AtomicBool,
    on_fatal: Arc<OnFatal>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serves `pool` on `input` and `output` until the input ends; answers why. `pid` goes into the
/// first frame. `on_fatal` is called (from another thread, with the output already closed) when
/// the worker ends itself by its own rule.
pub fn serve(
    input: &mut dyn Read,
    output: Box<dyn Write + Send>,
    pool: Arc<SessionPool>,
    settings: WorkerSettings,
    pid: u32,
    on_fatal: Arc<OnFatal>,
) -> WorkerExit {
    let worker = Arc::new(Worker {
        pool,
        output: Mutex::new(Some(output)),
        calls: Mutex::default(),
        call_ended: Condvar::new(),
        leases: Mutex::default(),
        next_lease: AtomicU64::new(1),
        settings,
        ended: AtomicBool::new(false),
        on_fatal,
    });
    worker.send(&FromWorker::Ready { pid });
    {
        let worker = Arc::clone(&worker);
        std::thread::spawn(move || worker.watch());
    }
    // A malformed frame ends the input as its end does: the host is gone or not one of ours.
    while let Ok(Some(request)) = read_frame::<ToWorker>(input) {
        Worker::handle(&worker, request);
    }
    worker.finish();
    WorkerExit::InputClosed
}

impl Worker {
    /// Sends one frame; once the output fails it is dropped (the host is gone and the input will
    /// end too).
    fn send(&self, frame: &FromWorker) {
        let mut output = locked(&self.output);
        if let Some(out) = output.as_mut()
            && write_frame(out.as_mut(), frame).is_err()
        {
            *output = None;
        }
    }

    fn handle(worker: &Arc<Worker>, request: ToWorker) {
        match request {
            ToWorker::Load { call, spec } => {
                worker.begin(call, CallKind::Load);
                let worker = Arc::clone(worker);
                std::thread::spawn(move || worker.load(call, &spec));
            }
            ToWorker::EmbedQuery { call, lease, text } => {
                Worker::model_call(worker, call, lease, move |embedder| {
                    embedder.embed_query(&text).map(|vector| vec![vector])
                });
            }
            ToWorker::EmbedDocuments { call, lease, texts } => {
                Worker::model_call(worker, call, lease, move |embedder| {
                    embedder.embed_documents(&texts)
                });
            }
            ToWorker::Release { lease } => {
                locked(&worker.leases).remove(&lease);
            }
            ToWorker::Forget { call, directory } => {
                worker.pool.forget_under(&directory);
                worker.send(&FromWorker::Done { call });
            }
            ToWorker::Terminate { call } => {
                let mut calls = locked(&worker.calls);
                if let Some(live) = calls.get_mut(&call)
                    && live.kind == CallKind::Model
                {
                    live.terminated_at.get_or_insert_with(Instant::now);
                    live.token.cancel();
                }
            }
        }
    }

    /// Registers a call (before its thread starts, so a `terminate` read next finds it).
    fn begin(&self, call: CallId, kind: CallKind) -> WorkToken {
        let token = WorkToken::new();
        locked(&self.calls).insert(
            call,
            LiveCall {
                kind,
                started: Instant::now(),
                token: token.clone(),
                terminated_at: None,
            },
        );
        token
    }

    /// The call has ended: a `terminate` for it reaches nothing from now on.
    fn end(&self, call: CallId) {
        locked(&self.calls).remove(&call);
        self.call_ended.notify_all();
    }

    fn load(&self, call: CallId, spec: &LoadSpec) {
        let network = spec.network();
        let on_blocked = |blocked: &ace_embed::resolve::Blocked| {
            self.send(&blocked_frame(call, blocked));
        };
        let on_download = |line: &str| {
            self.send(&FromWorker::Stderr {
                call,
                text: line.to_string(),
            });
        };
        let request = spec.request(network.as_ref(), Some(&on_blocked), Some(&on_download));
        let frame = match self.pool.lease(&request, &|_| {}) {
            Ok(lease) => {
                let session = SessionInfo {
                    model: lease.model().to_string(),
                    dimension: lease.dimension(),
                    max_chars: lease.max_chars(),
                    dtype: lease.dtype().name().to_string(),
                    gpu: lease.key().on_gpu(),
                    fresh: lease.fresh,
                    metrics: lease.metrics().into(),
                };
                let id = self.next_lease.fetch_add(1, Ordering::Relaxed);
                locked(&self.leases).insert(id, Arc::new(lease));
                FromWorker::Loaded {
                    call,
                    lease: id,
                    session,
                }
            }
            Err(error) => FromWorker::Failed {
                call,
                error: (&error).into(),
            },
        };
        self.send(&frame);
        self.end(call);
    }

    /// Runs one model call on `lease` on a thread of its own, bound to the call's own token.
    fn model_call(
        worker: &Arc<Worker>,
        call: CallId,
        lease: LeaseId,
        run: impl FnOnce(&mut dyn Embedder) -> Result<Vec<Vec<f32>>, EmbedError> + Send + 'static,
    ) {
        let token = worker.begin(call, CallKind::Model);
        let lease = locked(&worker.leases).get(&lease).cloned();
        let worker = Arc::clone(worker);
        std::thread::spawn(move || {
            let result: Result<(Vec<Vec<f32>>, EmbedderMetrics), EmbedError> = match lease {
                Some(lease) => lease.call(&token, |embedder| {
                    let vectors = run(embedder)?;
                    Ok((vectors, embedder.metrics()))
                }),
                None => Err(EmbedError::Runtime(format!(
                    "the embedding worker holds no lease {call}"
                ))),
            };
            // Answered before the call is removed, so the end of input waits for the answer;
            // a `terminate` in between reaches only this call's own token.
            worker.send(&match result {
                Ok((vectors, metrics)) => FromWorker::Vectors {
                    call,
                    vectors: vector_bits(&vectors),
                    metrics: metrics.into(),
                },
                Err(error) => FromWorker::Failed {
                    call,
                    error: (&error).into(),
                },
            });
            worker.end(call);
        });
    }

    /// The worker's own rules, checked a few times per grace period.
    fn watch(&self) {
        let tick = (self.settings.stop_grace.min(self.settings.load_limit) / 20)
            .clamp(Duration::from_millis(5), Duration::from_millis(500));
        while !self.ended.load(Ordering::Relaxed) {
            std::thread::sleep(tick);
            let fatal = locked(&self.calls).values().find_map(|live| {
                if live
                    .terminated_at
                    .is_some_and(|at| at.elapsed() >= self.settings.stop_grace)
                {
                    Some(WorkerExit::CallWouldNotStop)
                } else if live.kind == CallKind::Load
                    && live.started.elapsed() >= self.settings.load_limit
                {
                    Some(WorkerExit::LoadTooLong)
                } else {
                    None
                }
            });
            if let Some(cause) = fatal {
                self.ended.store(true, Ordering::Relaxed);
                // The host sees its pipe close and fails the calls it waits for.
                locked(&self.output).take();
                (self.on_fatal)(cause);
                return;
            }
        }
    }

    /// The input ended: calls in progress get [`WorkerSettings::finish_on_close`], then every
    /// lease is dropped.
    fn finish(&self) {
        let deadline = Instant::now() + self.settings.finish_on_close;
        let mut calls = locked(&self.calls);
        while !calls.is_empty() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            calls = self
                .call_ended
                .wait_timeout(calls, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        drop(calls);
        self.ended.store(true, Ordering::Relaxed);
        locked(&self.leases).clear();
        locked(&self.output).take();
    }
}
