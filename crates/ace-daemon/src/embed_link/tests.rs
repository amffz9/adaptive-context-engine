//! EmbedLink's, SessionPool's and Lifecycle's worker rows, with workers served on threads of the
//! test over real pipes (the production worker is the same `serve` in its own process; the
//! process tests are in `ace-cli`). A test kills a worker by closing its output, which is what
//! its host sees when a worker process dies.

use super::host::{LinkTiming, LinkedLoader, SpawnWorker, WORKER_ENDED, WorkerLink, WorkerPipes};
use super::wire::{FromWorker, LoadSpec, ToWorker, read_frame, write_frame};
use super::worker::{WorkerExit, WorkerSettings, serve};
use crate::jobs::{Job, Jobs, Timing};
use crate::session_pool::tests::{ModelDir, request};
use crate::session_pool::{Load, SessionPool};
use ace_core::embedding::{EmbedDevice, EmbedDtype};
use ace_core::work::WorkToken;
use ace_embed::{EmbedError, Embedder, EmbedderLoader, LoadRequest, Network};
use std::io::{PipeWriter, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest any test waits for something that should happen.
const CEILING: Duration = Duration::from_secs(30);

/// A worker's output that the test can close.
type SharedOut = Arc<Mutex<Option<PipeWriter>>>;

struct SharedWriter(SharedOut);

impl Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self.0.lock().unwrap().as_mut() {
            Some(out) => out.write(bytes),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.lock().unwrap().as_mut() {
            Some(out) => out.flush(),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }
}

/// The worker dropping its output closes it, as a process's exit does.
impl Drop for SharedWriter {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

/// Closes the latest worker's output: to its host, the worker died.
#[derive(Debug, Default)]
struct Kill {
    outputs: Mutex<Vec<SharedOut>>,
}

impl Kill {
    fn latest(&self) {
        if let Some(out) = self.outputs.lock().unwrap().last() {
            out.lock().unwrap().take();
        }
    }
}

/// Starts workers on threads of the test, each with a pool of its own (a new process has none).
struct Workers {
    load: Arc<Load>,
    settings: WorkerSettings,
    start_delay: Duration,
    starts: AtomicUsize,
    kill: Arc<Kill>,
    exits: Arc<Mutex<Vec<WorkerExit>>>,
}

impl std::fmt::Debug for Workers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workers")
            .field("starts", &self.starts)
            .finish_non_exhaustive()
    }
}

impl Workers {
    fn new(load: Arc<Load>) -> Workers {
        Workers {
            load,
            settings: WorkerSettings::default(),
            start_delay: Duration::ZERO,
            starts: AtomicUsize::new(0),
            kill: Arc::default(),
            exits: Arc::default(),
        }
    }

    fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
}

impl SpawnWorker for Workers {
    fn spawn(&self) -> std::io::Result<WorkerPipes> {
        let (mut worker_in, host_in) = std::io::pipe()?;
        let (host_out, worker_out) = std::io::pipe()?;
        let out: SharedOut = Arc::new(Mutex::new(Some(worker_out)));
        self.kill.outputs.lock().unwrap().push(Arc::clone(&out));
        let number = self.starts.fetch_add(1, Ordering::SeqCst) as u32 + 1;
        let (load, settings, delay, exits) = (
            Arc::clone(&self.load),
            self.settings,
            self.start_delay,
            Arc::clone(&self.exits),
        );
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let exit = serve(
                &mut worker_in,
                Box::new(SharedWriter(out)),
                Arc::new(SessionPool::with_load(load)),
                settings,
                number,
                Arc::new({
                    let exits = Arc::clone(&exits);
                    move |cause| exits.lock().unwrap().push(cause)
                }),
            );
            exits.lock().unwrap().push(exit);
        });
        Ok(WorkerPipes {
            input: Box::new(host_in),
            output: Box::new(host_out),
            process: None,
        })
    }
}

/// What a scripted call sees.
struct Call<'a> {
    texts: &'a [String],
    token: Option<&'a WorkToken>,
}

type Script = dyn Fn(&Call<'_>) -> Result<(), EmbedError> + Send + Sync;

/// The fake embedder, running `script` before each call.
struct Scripted {
    inner: Box<dyn Embedder>,
    token: Option<WorkToken>,
    script: Arc<Script>,
}

impl Embedder for Scripted {
    fn model(&self) -> &str {
        self.inner.model()
    }
    fn dimension(&self) -> usize {
        self.inner.dimension()
    }
    fn max_chars(&self) -> usize {
        self.inner.max_chars()
    }
    fn dtype(&self) -> EmbedDtype {
        self.inner.dtype()
    }
    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        (self.script)(&Call {
            texts,
            token: self.token.as_ref(),
        })?;
        self.inner.embed_documents(texts)
    }
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        let texts = [text.to_string()];
        (self.script)(&Call {
            texts: &texts,
            token: self.token.as_ref(),
        })?;
        self.inner.embed_query(text)
    }
    fn bind(&mut self, token: Option<&WorkToken>) {
        self.token = token.cloned();
    }
}

/// Loads the fake embedder running `script`, counting loads.
fn scripted(script: Arc<Script>, loads: &Arc<AtomicUsize>) -> Arc<Load> {
    let loads = Arc::clone(loads);
    Arc::new(move |request: &LoadRequest<'_>| {
        loads.fetch_add(1, Ordering::SeqCst);
        let inner = ace_embed::load(&LoadRequest {
            fake: true,
            ..*request
        })?;
        Ok(Box::new(Scripted {
            inner,
            token: None,
            script: Arc::clone(&script),
        }) as Box<dyn Embedder>)
    })
}

fn plain() -> Arc<Script> {
    Arc::new(|_: &Call<'_>| Ok(()))
}

/// Blocks until the call's token is cancelled (then fails as a terminated call does), telling
/// `started` when it begins.
fn until_terminated(started: Sender<()>) -> impl Fn(&Call<'_>) -> Result<(), EmbedError> {
    let started = Mutex::new(started);
    move |call: &Call<'_>| {
        let _ = started.lock().unwrap().send(());
        let begun = Instant::now();
        while begun.elapsed() < CEILING {
            if call.token.is_some_and(WorkToken::is_cancelled) {
                return Err(EmbedError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }
}

struct Setup {
    jobs: Jobs,
    workers: Arc<Workers>,
    link: Arc<WorkerLink>,
}

impl Setup {
    fn new(workers: Workers, timing: LinkTiming) -> Setup {
        let workers = Arc::new(workers);
        let spawner: Arc<dyn SpawnWorker> = Arc::clone(&workers) as Arc<dyn SpawnWorker>;
        Setup {
            jobs: Jobs::new(8, Timing::default()),
            link: Arc::new(WorkerLink::new(spawner, timing, None)),
            workers,
        }
    }

    fn plain(load: Arc<Load>) -> Setup {
        Setup::new(Workers::new(load), LinkTiming::default())
    }

    fn job(&self) -> Arc<Job> {
        self.jobs.register(&["query".to_string()]).unwrap()
    }

    fn loader(&self, job: &Arc<Job>) -> LinkedLoader {
        LinkedLoader::new(Arc::clone(&self.link), Arc::clone(job))
    }

    fn query(&self, request: &LoadRequest<'_>, text: &str) -> Result<Vec<f32>, EmbedError> {
        let job = self.job();
        self.loader(&job).load(request)?.embed_query(text)
    }
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let begun = Instant::now();
    while !done() {
        assert!(begun.elapsed() < CEILING, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn texts(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

/// SessionPool row: two jobs, one key: one worker, one load, both answered, and the vectors are
/// the in-process ones bit for bit.
#[test]
fn two_jobs_share_one_worker_and_one_load() {
    let loads = Arc::new(AtomicUsize::new(0));
    let setup = Setup::plain(scripted(plain(), &loads));
    let (a, b) = (setup.job(), setup.job());
    let mut first = setup.loader(&a).load(&request(true, "fake")).unwrap();
    let mut second = setup.loader(&b).load(&request(true, "fake")).unwrap();
    let words = texts(&["alpha", "beta gamma", ""]);
    let linked = first.embed_documents(&words).unwrap();
    let query = second.embed_query("alpha").unwrap();
    let mut direct = ace_embed::load(&request(true, "fake")).unwrap();
    let expected = direct.embed_documents(&words).unwrap();
    let bits = |vectors: &[Vec<f32>]| -> Vec<Vec<u32>> {
        vectors
            .iter()
            .map(|vector| vector.iter().map(|value| value.to_bits()).collect())
            .collect()
    };
    assert_eq!(bits(&linked), bits(&expected));
    assert_eq!(
        bits(&[query]),
        bits(&[direct.embed_query("alpha").unwrap()])
    );
    assert_eq!(first.dimension(), direct.dimension());
    assert_eq!(first.model(), "fake");
    assert_eq!(setup.workers.starts(), 1);
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    assert_eq!(setup.link.loads(), 1);
}

/// SessionPool row: a missing model fails as a load fails one-shot, and the failure is
/// remembered (no second load attempt within the minute).
#[test]
fn a_missing_model_fails_as_one_shot_and_is_remembered() {
    let setup = Setup::new(
        Workers::new(Arc::new(|request: &LoadRequest<'_>| {
            ace_embed::load(request)
        })),
        LinkTiming::default(),
    );
    let model = "Snowflake/snowflake-arctic-embed-xs";
    let linked = setup.query(&request(false, model), "x").unwrap_err();
    let direct = ace_embed::load(&request(false, model)).err().unwrap();
    assert_eq!(linked, direct);
    assert!(matches!(linked, EmbedError::Unavailable { .. }));
    assert_eq!(
        setup.query(&request(false, "nope"), "x").unwrap_err(),
        EmbedError::UnknownModel("nope".into())
    );
    assert_eq!(setup.link.loads(), 0);
}

/// SessionPool row: a proxy set for the client only reaches the worker's load in the request.
#[test]
fn the_network_settings_travel_in_the_request() {
    let seen: Arc<Mutex<Vec<Option<Network>>>> = Arc::default();
    let load: Arc<Load> = {
        let seen = Arc::clone(&seen);
        Arc::new(move |request: &LoadRequest<'_>| {
            seen.lock().unwrap().push(request.network.cloned());
            if let Some(on_download) = request.on_download {
                on_download("[ace] downloading x/model.onnx (1.0 MB)...");
            }
            ace_embed::load(&LoadRequest {
                fake: true,
                ..*request
            })
        })
    };
    let setup = Setup::plain(load);
    let models = ModelDir::new("proxy");
    let network = Network {
        endpoint: None,
        proxy: Some("http://proxy.example:3128".into()),
        no_proxy: Some("localhost".into()),
    };
    let lines: Mutex<Vec<String>> = Mutex::default();
    let on_download = |line: &str| lines.lock().unwrap().push(line.to_string());
    let job = setup.job();
    setup
        .loader(&job)
        .load(&LoadRequest {
            allow_download: true,
            network: Some(&network),
            on_download: Some(&on_download),
            ..models.request()
        })
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![Some(network)]);
    assert_eq!(
        *lines.lock().unwrap(),
        vec!["[ace] downloading x/model.onnx (1.0 MB)...".to_string()]
    );
}

/// EmbedLink and Lifecycle rows: a worker holding a GPU session is closed after the GPU idle
/// time (a CPU-only one is not), the host stays, and the next query starts a new worker.
#[test]
fn an_idle_worker_is_closed_and_started_again_on_the_next_need() {
    let loads = Arc::new(AtomicUsize::new(0));
    let timing = LinkTiming {
        idle: Duration::from_secs(3600),
        gpu_idle: Duration::from_millis(150),
    };
    let setup = Setup::new(Workers::new(scripted(plain(), &loads)), timing);
    let models = ModelDir::new("idle");
    // CPU only: kept.
    setup.query(&models.request(), "x").unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(setup.link.running());
    // A GPU session: closed once idle.
    let gpu = LoadRequest {
        device: EmbedDevice::Dml,
        ..models.request()
    };
    setup.query(&gpu, "x").unwrap();
    wait_until("the idle worker to be closed", || !setup.link.running());
    wait_until("the worker to exit", || {
        setup
            .workers
            .exits
            .lock()
            .unwrap()
            .contains(&WorkerExit::InputClosed)
    });
    assert_eq!(setup.workers.starts(), 1);
    let vector = setup.query(&gpu, "x").unwrap();
    assert_eq!(vector.len(), 16);
    assert_eq!(setup.workers.starts(), 2);
    assert_eq!(loads.load(Ordering::SeqCst), 3);
}

/// EmbedLink row: a worker slow to start is waited for; the answer is the model's.
#[test]
fn a_slow_worker_start_is_waited_for() {
    let loads = Arc::new(AtomicUsize::new(0));
    let mut workers = Workers::new(scripted(plain(), &loads));
    workers.start_delay = Duration::from_millis(700);
    let setup = Setup::new(workers, LinkTiming::default());
    let begun = Instant::now();
    assert_eq!(setup.query(&request(true, "fake"), "x").unwrap().len(), 16);
    assert!(begun.elapsed() >= Duration::from_millis(700));
}

/// EmbedLink row: a worker killed during a batch is started again and the batch sent again.
#[test]
fn a_worker_killed_mid_batch_is_restarted_and_the_batch_sent_again() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (started, in_call) = channel();
    let first_call = Arc::new(AtomicBool::new(true));
    let script: Arc<Script> = {
        let first_call = Arc::clone(&first_call);
        let block = until_terminated(started);
        Arc::new(move |call: &Call<'_>| {
            if first_call.swap(false, Ordering::SeqCst) {
                block(call)
            } else {
                Ok(())
            }
        })
    };
    let setup = Setup::plain(scripted(script, &loads));
    let job = setup.job();
    let mut embedder = setup.loader(&job).load(&request(true, "fake")).unwrap();
    let kill = Arc::clone(&setup.workers.kill);
    let killer = std::thread::spawn(move || {
        in_call.recv_timeout(CEILING).unwrap();
        kill.latest();
    });
    let words = texts(&["a", "b"]);
    let vectors = embedder.embed_documents(&words).unwrap();
    killer.join().unwrap();
    assert_eq!(vectors.len(), 2);
    assert_eq!(setup.workers.starts(), 2);
    assert_eq!(loads.load(Ordering::SeqCst), 2);
    assert!(!job.token.is_cancelled());
}

/// A worker that dies under the call twice fails that call (not as a missing model, so a query
/// never turns lexical), and the next call works.
#[test]
fn a_worker_dying_twice_fails_the_call_and_the_next_call_works() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (started, in_call) = channel();
    let deaths = Arc::new(AtomicUsize::new(2));
    let script: Arc<Script> = {
        let deaths = Arc::clone(&deaths);
        let block = until_terminated(started);
        Arc::new(move |call: &Call<'_>| {
            if deaths
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok()
            {
                block(call)
            } else {
                Ok(())
            }
        })
    };
    let setup = Setup::plain(scripted(script, &loads));
    let kill = Arc::clone(&setup.workers.kill);
    let killer = std::thread::spawn(move || {
        for _ in 0..2 {
            in_call.recv_timeout(CEILING).unwrap();
            kill.latest();
        }
    });
    let failed = setup.query(&request(true, "fake"), "x").unwrap_err();
    killer.join().unwrap();
    assert_eq!(failed, EmbedError::Runtime(WORKER_ENDED.to_string()));
    assert_eq!(setup.workers.starts(), 2);
    assert_eq!(setup.query(&request(true, "fake"), "x").unwrap().len(), 16);
    assert_eq!(setup.workers.starts(), 3);
}

/// EmbedLink row: every load crashes the worker: the query fails as a model error, not as a
/// missing model.
#[test]
fn every_load_crashing_the_worker_fails_the_query() {
    let kill = Arc::new(Kill::default());
    let load: Arc<Load> = {
        let kill = Arc::clone(&kill);
        Arc::new(move |_: &LoadRequest<'_>| {
            kill.latest();
            Err(EmbedError::Runtime(
                "unreachable: the worker is dead".into(),
            ))
        })
    };
    let mut workers = Workers::new(load);
    workers.kill = Arc::clone(&kill);
    let setup = Setup::new(workers, LinkTiming::default());
    let failed = setup.query(&request(true, "fake"), "x").unwrap_err();
    assert_eq!(failed, EmbedError::Runtime(WORKER_ENDED.to_string()));
    assert_eq!(setup.workers.starts(), 2);
}

/// Lifecycle row: a model call that ignores its `terminate` ends the worker after the grace;
/// the host sees the pipe close, the cancelled job ends, and the next call gets a new worker.
#[test]
fn a_call_that_ignores_terminate_ends_the_worker() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (started, in_call) = channel();
    let stubborn = Arc::new(AtomicBool::new(true));
    let script: Arc<Script> = {
        let stubborn = Arc::clone(&stubborn);
        let started = Mutex::new(started);
        Arc::new(move |_: &Call<'_>| {
            if stubborn.swap(false, Ordering::SeqCst) {
                let _ = started.lock().unwrap().send(());
                // Ignores its token: only the end of the worker ends it.
                std::thread::sleep(CEILING);
            }
            Ok(())
        })
    };
    let mut workers = Workers::new(scripted(script, &loads));
    workers.settings.stop_grace = Duration::from_millis(200);
    workers.settings.finish_on_close = Duration::from_millis(50);
    let setup = Setup::new(workers, LinkTiming::default());
    let job = setup.job();
    let mut embedder = setup.loader(&job).load(&request(true, "fake")).unwrap();
    let cancel = {
        let job = Arc::clone(&job);
        std::thread::spawn(move || {
            in_call.recv_timeout(CEILING).unwrap();
            job.token.cancel();
        })
    };
    let begun = Instant::now();
    assert_eq!(embedder.embed_query("x"), Err(EmbedError::Cancelled));
    cancel.join().unwrap();
    assert!(begun.elapsed() >= Duration::from_millis(200));
    assert!(begun.elapsed() < Duration::from_secs(10));
    assert!(
        setup
            .workers
            .exits
            .lock()
            .unwrap()
            .contains(&WorkerExit::CallWouldNotStop)
    );
    assert_eq!(setup.query(&request(true, "fake"), "y").unwrap().len(), 16);
    assert_eq!(setup.workers.starts(), 2);
}

/// Cancelling one job ends its own call only: another job's call on another session runs to its
/// end, and after it a third call on the terminated job's key loads afresh (that session was in
/// doubt).
#[test]
fn a_cancelled_job_ends_its_own_call_only() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (started, in_call) = channel();
    let block = until_terminated(started);
    let (b_started, b_in_call) = channel::<()>();
    let b_go = Arc::new(AtomicBool::new(false));
    let script: Arc<Script> = {
        let b_go = Arc::clone(&b_go);
        let b_started = Mutex::new(b_started);
        Arc::new(
            move |call: &Call<'_>| match call.texts.first().map(String::as_str) {
                Some("a") => block(call),
                Some("b") => {
                    let _ = b_started.lock().unwrap().send(());
                    wait_until("b's go", || b_go.load(Ordering::SeqCst));
                    Ok(())
                }
                _ => Ok(()),
            },
        )
    };
    let setup = Setup::plain(scripted(script, &loads));
    let (a, b) = (setup.job(), setup.job());
    let fp32 = LoadRequest {
        dtype: EmbedDtype::Fp32,
        ..request(true, "fake")
    };
    let mut first = setup.loader(&a).load(&request(true, "fake")).unwrap();
    let mut second = setup.loader(&b).load(&fp32).unwrap();
    let a_call = std::thread::spawn(move || first.embed_query("a"));
    let b_call = std::thread::spawn(move || second.embed_query("b"));
    in_call.recv_timeout(CEILING).unwrap();
    b_in_call.recv_timeout(CEILING).unwrap();
    setup.jobs.cancel(a.id);
    assert_eq!(a_call.join().unwrap(), Err(EmbedError::Cancelled));
    b_go.store(true, Ordering::SeqCst);
    assert_eq!(b_call.join().unwrap().unwrap().len(), 16);
    assert!(!b.token.is_cancelled());
    assert_eq!(setup.workers.starts(), 1);
    // A's session was discarded; B's is kept.
    setup.query(&request(true, "fake"), "c").unwrap();
    setup.query(&fp32, "c").unwrap();
    assert_eq!(loads.load(Ordering::SeqCst), 3);
}

/// SessionPool row, through the host: job A's call has returned and job B's runs; cancelling A
/// now reaches nothing, and B is unaffected.
#[test]
fn a_late_cancel_reaches_no_other_call() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (b_started, b_in_call) = channel::<()>();
    let b_go = Arc::new(AtomicBool::new(false));
    let script: Arc<Script> = {
        let b_go = Arc::clone(&b_go);
        let b_started = Mutex::new(b_started);
        Arc::new(move |call: &Call<'_>| {
            if call.texts.first().map(String::as_str) == Some("b") {
                let _ = b_started.lock().unwrap().send(());
                wait_until("b's go", || b_go.load(Ordering::SeqCst));
                if call.token.is_some_and(WorkToken::is_cancelled) {
                    return Err(EmbedError::Cancelled);
                }
            }
            Ok(())
        })
    };
    let setup = Setup::plain(scripted(script, &loads));
    let (a, b) = (setup.job(), setup.job());
    let mut first = setup.loader(&a).load(&request(true, "fake")).unwrap();
    let mut second = setup.loader(&b).load(&request(true, "fake")).unwrap();
    first.embed_query("a").unwrap();
    let b_call = std::thread::spawn(move || second.embed_query("b"));
    b_in_call.recv_timeout(CEILING).unwrap();
    setup.jobs.cancel(a.id);
    b_go.store(true, Ordering::SeqCst);
    assert_eq!(b_call.join().unwrap().unwrap().len(), 16);
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

/// One worker on raw pipes.
struct RawWorker {
    to_worker: PipeWriter,
    from_worker: Receiver<FromWorker>,
    exit: Receiver<WorkerExit>,
}

impl RawWorker {
    fn start(load: Arc<Load>, settings: WorkerSettings) -> RawWorker {
        let (mut worker_in, to_worker) = std::io::pipe().unwrap();
        let (mut host_out, worker_out) = std::io::pipe().unwrap();
        let (exit_tx, exit) = channel();
        std::thread::spawn(move || {
            let exit = serve(
                &mut worker_in,
                Box::new(worker_out),
                Arc::new(SessionPool::with_load(load)),
                settings,
                1,
                Arc::new(|_| {}),
            );
            let _ = exit_tx.send(exit);
        });
        let (frames, from_worker) = channel();
        std::thread::spawn(move || {
            while let Ok(Some(frame)) = read_frame::<FromWorker>(&mut host_out) {
                if frames.send(frame).is_err() {
                    break;
                }
            }
        });
        let worker = RawWorker {
            to_worker,
            from_worker,
            exit,
        };
        assert_eq!(worker.next(), FromWorker::Ready { pid: 1 });
        worker
    }

    fn send(&mut self, request: &ToWorker) {
        write_frame(&mut self.to_worker, request).unwrap();
    }

    fn next(&self) -> FromWorker {
        self.from_worker.recv_timeout(CEILING).unwrap()
    }
}

/// SessionPool row on the worker's own pipes: call 2 has returned, call 3 runs; a late
/// `terminate` for call 2 leaves call 3 alone.
#[test]
fn a_late_terminate_on_the_pipe_reaches_no_other_call() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (started, in_call) = channel::<()>();
    let go = Arc::new(AtomicBool::new(false));
    let script: Arc<Script> = {
        let go = Arc::clone(&go);
        let started = Mutex::new(started);
        Arc::new(move |call: &Call<'_>| {
            if call.texts.first().map(String::as_str) == Some("slow") {
                let _ = started.lock().unwrap().send(());
                wait_until("go", || go.load(Ordering::SeqCst));
                if call.token.is_some_and(WorkToken::is_cancelled) {
                    return Err(EmbedError::Cancelled);
                }
            }
            Ok(())
        })
    };
    let mut worker = RawWorker::start(scripted(script, &loads), WorkerSettings::default());
    worker.send(&ToWorker::Load {
        call: 1,
        spec: LoadSpec::of(&request(true, "fake")),
    });
    let FromWorker::Loaded { lease, session, .. } = worker.next() else {
        panic!("not loaded")
    };
    assert!(session.fresh && !session.gpu);
    worker.send(&ToWorker::EmbedQuery {
        call: 2,
        lease,
        text: "quick".into(),
    });
    assert!(matches!(worker.next(), FromWorker::Vectors { call: 2, .. }));
    worker.send(&ToWorker::EmbedQuery {
        call: 3,
        lease,
        text: "slow".into(),
    });
    in_call.recv_timeout(CEILING).unwrap();
    worker.send(&ToWorker::Terminate { call: 2 });
    // The worker reads in order: once `forget` is answered, the terminate was handled.
    worker.send(&ToWorker::Forget {
        call: 4,
        directory: "/nowhere".into(),
    });
    assert_eq!(worker.next(), FromWorker::Done { call: 4 });
    go.store(true, Ordering::SeqCst);
    assert!(matches!(worker.next(), FromWorker::Vectors { call: 3, .. }));
    // A terminate in time does end the call.
    go.store(false, Ordering::SeqCst);
    worker.send(&ToWorker::EmbedQuery {
        call: 5,
        lease,
        text: "slow".into(),
    });
    in_call.recv_timeout(CEILING).unwrap();
    worker.send(&ToWorker::Terminate { call: 5 });
    worker.send(&ToWorker::Forget {
        call: 6,
        directory: "/nowhere".into(),
    });
    assert_eq!(worker.next(), FromWorker::Done { call: 6 });
    go.store(true, Ordering::SeqCst);
    assert!(matches!(
        worker.next(),
        FromWorker::Failed {
            call: 5,
            error: super::wire::ErrorSpec::Cancelled
        }
    ));
    drop(worker.to_worker);
    assert_eq!(
        worker.exit.recv_timeout(CEILING).unwrap(),
        WorkerExit::InputClosed
    );
}

/// Lifecycle row: at the end of its input the worker lets a call in progress finish (within the
/// grace) and exits.
#[test]
fn the_worker_exits_at_the_end_of_its_input_after_finishing_calls() {
    let loads = Arc::new(AtomicUsize::new(0));
    let (started, in_call) = channel::<()>();
    let script: Arc<Script> = {
        let started = Mutex::new(started);
        Arc::new(move |_: &Call<'_>| {
            let _ = started.lock().unwrap().send(());
            std::thread::sleep(Duration::from_millis(200));
            Ok(())
        })
    };
    let mut worker = RawWorker::start(scripted(script, &loads), WorkerSettings::default());
    worker.send(&ToWorker::Load {
        call: 1,
        spec: LoadSpec::of(&request(true, "fake")),
    });
    let FromWorker::Loaded { lease, .. } = worker.next() else {
        panic!("not loaded")
    };
    worker.send(&ToWorker::EmbedQuery {
        call: 2,
        lease,
        text: "x".into(),
    });
    in_call.recv_timeout(CEILING).unwrap();
    let RawWorker {
        to_worker,
        from_worker,
        exit,
    } = worker;
    drop(to_worker);
    assert!(matches!(
        from_worker.recv_timeout(CEILING).unwrap(),
        FromWorker::Vectors { call: 2, .. }
    ));
    assert_eq!(exit.recv_timeout(CEILING).unwrap(), WorkerExit::InputClosed);
}

/// A job cancelled while its model loads stops waiting at once; the worker finishes the load,
/// and the lease nobody waits for is released.
#[test]
fn a_cancel_during_a_load_stops_the_wait() {
    let (started, loading) = channel::<()>();
    let release = Arc::new(AtomicBool::new(false));
    let load: Arc<Load> = {
        let release = Arc::clone(&release);
        let started = Mutex::new(started);
        Arc::new(move |request: &LoadRequest<'_>| {
            let _ = started.lock().unwrap().send(());
            wait_until("the load's release", || release.load(Ordering::SeqCst));
            ace_embed::load(&LoadRequest {
                fake: true,
                ..*request
            })
        })
    };
    let setup = Setup::plain(load);
    let job = setup.job();
    let cancel = {
        let job = Arc::clone(&job);
        std::thread::spawn(move || {
            loading.recv_timeout(CEILING).unwrap();
            job.token.cancel();
        })
    };
    let failed = setup.loader(&job).load(&request(true, "fake")).err();
    cancel.join().unwrap();
    assert_eq!(failed, Some(EmbedError::Cancelled));
    release.store(true, Ordering::SeqCst);
    // The load finishes in the worker and is kept: the next job finds it loaded.
    assert_eq!(setup.query(&request(true, "fake"), "x").unwrap().len(), 16);
    assert_eq!(setup.link.loads(), 0);
    assert_eq!(setup.workers.starts(), 1);
}
