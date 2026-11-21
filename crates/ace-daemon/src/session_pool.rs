//! SessionPool: loaded embedders kept between jobs, in the embedding worker (`ace daemon worker`)
//! or, for tests, in the host itself.
//!
//! A session is one loaded embedder, named by a [`SessionKey`]: the directory its files resolve
//! to, the model, precision, device, thread count, and the model file's length and modification
//! time, so a replaced file loads afresh. At most [`MAX_SESSIONS`] are kept; a new one evicts the
//! least recently used idle one, and when none is idle the new one serves its caller only. A
//! failed load is remembered for [`FAILED_LOAD_KEPT`] and answered with the same error. A
//! [`Lease`] keeps its session from eviction; each model call has the session to itself and is
//! bound to a token of its own, so ending that call reaches no other; a session whose call was
//! cut short is discarded, not reused.

use crate::jobs::Job;
use ace_core::embedding::{EmbedDevice, EmbedDtype, embed_model};
use ace_core::work::WorkToken;
use ace_embed::{EmbedError, Embedder, EmbedderLoader, EmbedderMetrics, LoadRequest};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// Sessions kept at once.
pub const MAX_SESSIONS: usize = 2;
/// How long a failed load is answered from memory instead of being tried again.
pub const FAILED_LOAD_KEPT: Duration = Duration::from_secs(60);

/// What makes two loads the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionKey {
    pub model_dir: PathBuf,
    pub model: String,
    pub dtype: EmbedDtype,
    pub device: EmbedDevice,
    pub threads: Option<usize>,
    pub fake: bool,
    /// The model file's length and modification time (`None` when it is missing).
    pub model_file: Option<(u64, SystemTime)>,
}

impl SessionKey {
    /// Whether the session runs on a GPU (or may: `auto`), so its memory is wanted back sooner.
    pub fn on_gpu(&self) -> bool {
        !self.fake && self.device != EmbedDevice::Cpu
    }
}

/// The key for `request`, resolving the model's directory as a load would (refused reads go to
/// the request's `on_blocked`, as a load reports them).
fn session_key(request: &LoadRequest<'_>) -> Result<SessionKey, EmbedError> {
    if request.fake {
        return Ok(SessionKey {
            model_dir: PathBuf::new(),
            model: String::new(),
            dtype: request.dtype,
            device: EmbedDevice::Cpu,
            threads: None,
            fake: true,
            model_file: None,
        });
    }
    let model = embed_model(request.model)
        .ok_or_else(|| EmbedError::UnknownModel(request.model.to_string()))?;
    let model_file = request.dtype.model_file(model);
    let required = ace_embed::files::required_files(model, model_file);
    let resolved = ace_embed::resolve::resolve(
        model,
        &required,
        &ace_embed::resolve::ModelSources {
            user_cache: request.cache_dir,
            explicit: request.explicit_cache,
            repo_models: request.repo_models,
        },
        request.allow_download,
        &|source, target| std::fs::hard_link(source, target),
    );
    if let Some(report) = request.on_blocked {
        for blocked in &resolved.blocked {
            report(blocked);
        }
    }
    let stamp = std::fs::metadata(ace_embed::files::model_file_path(
        &resolved.dir,
        model,
        model_file,
    ))
    .ok()
    .and_then(|metadata| Some((metadata.len(), metadata.modified().ok()?)));
    Ok(SessionKey {
        model_dir: resolved.dir,
        model: model.name.to_string(),
        dtype: request.dtype,
        device: request.device,
        threads: request.threads,
        fake: false,
        model_file: stamp,
    })
}

/// One kept embedder.
struct Session {
    key: SessionKey,
    embedder: Mutex<Box<dyn Embedder>>,
    model: String,
    dimension: usize,
    max_chars: usize,
    dtype: EmbedDtype,
    last_used: Mutex<Instant>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl Session {
    fn embedder(&self) -> MutexGuard<'_, Box<dyn Embedder>> {
        self.embedder.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A load that failed, answered from memory for [`FAILED_LOAD_KEPT`].
#[derive(Debug)]
struct Failure {
    key: SessionKey,
    /// A load that may download is not answered by the failure of one that may not.
    allow_download: bool,
    at: Instant,
    error: EmbedError,
}

/// How a session is loaded: `ace_embed::load`, or a test's own embedder.
pub type Load = dyn Fn(&LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> + Send + Sync;

/// Loaded sessions.
#[derive(Default)]
pub struct SessionPool {
    sessions: Mutex<Vec<Arc<Session>>>,
    failures: Mutex<Vec<Failure>>,
    /// Serialises loads, so jobs that need the same key wait for one load.
    loading: Mutex<()>,
    loads: AtomicU64,
    /// Replaces `ace_embed::load` (tests).
    load: Option<Arc<Load>>,
}

impl std::fmt::Debug for SessionPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionPool")
            .field("sessions", &self.sessions)
            .field("loads", &self.loads)
            .finish_non_exhaustive()
    }
}

impl SessionPool {
    /// A pool that loads through `load` instead of `ace_embed::load`.
    pub fn with_load(load: Arc<Load>) -> SessionPool {
        SessionPool {
            load: Some(load),
            ..SessionPool::default()
        }
    }

    /// Drops the idle sessions whose model files are under `directory` (it is being deleted).
    pub fn forget_under(&self, directory: &Path) {
        self.sessions().retain(|session| {
            session.key.fake
                || !session.key.model_dir.starts_with(directory)
                || Arc::strong_count(session) > 1
        });
    }

    fn sessions(&self) -> MutexGuard<'_, Vec<Arc<Session>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Models loaded so far.
    pub fn loads(&self) -> u64 {
        self.loads.load(Ordering::Relaxed)
    }

    /// Sessions kept now.
    pub fn len(&self) -> usize {
        self.sessions().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn find(&self, key: &SessionKey) -> Option<Arc<Session>> {
        let sessions = self.sessions();
        let session = sessions.iter().find(|session| &session.key == key)?;
        *session
            .last_used
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Instant::now();
        Some(Arc::clone(session))
    }

    /// The failure remembered for `key`, forgetting those older than [`FAILED_LOAD_KEPT`].
    fn failure(&self, key: &SessionKey, allow_download: bool) -> Option<EmbedError> {
        let mut failures = self.failures.lock().unwrap_or_else(PoisonError::into_inner);
        failures.retain(|failure| failure.at.elapsed() < FAILED_LOAD_KEPT);
        failures
            .iter()
            .find(|failure| &failure.key == key && failure.allow_download == allow_download)
            .map(|failure| failure.error.clone())
    }

    /// A lease on the session for `request`, loading it through `ace_embed::load` when absent
    /// (`on_loading(true)` before the load, `on_loading(false)` after it). One load per key: a
    /// caller that needs a key being loaded waits for it.
    pub fn lease(
        self: &Arc<Self>,
        request: &LoadRequest<'_>,
        on_loading: &dyn Fn(bool),
    ) -> Result<Lease, EmbedError> {
        let key = session_key(request)?;
        if let Some(session) = self.find(&key) {
            return Ok(self.lent(session, false));
        }
        let _loading = self.loading.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = self.find(&key) {
            return Ok(self.lent(session, false));
        }
        if let Some(error) = self.failure(&key, request.allow_download) {
            return Err(error);
        }
        on_loading(true);
        // Refused reads were reported while resolving the key.
        let request_without_report = LoadRequest {
            on_blocked: None,
            ..*request
        };
        let loaded = match &self.load {
            Some(load) => load(&request_without_report),
            None => ace_embed::load(&request_without_report),
        };
        on_loading(false);
        let embedder = match loaded {
            Ok(embedder) => embedder,
            Err(error) => {
                self.failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(Failure {
                        key,
                        allow_download: request.allow_download,
                        at: Instant::now(),
                        error: error.clone(),
                    });
                return Err(error);
            }
        };
        self.loads.fetch_add(1, Ordering::Relaxed);
        let session = Arc::new(Session {
            // A download (never for a lookup) may have created the model file meanwhile.
            key: session_key(&request_without_report).unwrap_or(key),
            model: embedder.model().to_string(),
            dimension: embedder.dimension(),
            max_chars: embedder.max_chars(),
            dtype: embedder.dtype(),
            embedder: Mutex::new(embedder),
            last_used: Mutex::new(Instant::now()),
        });
        self.keep(&session);
        Ok(self.lent(session, true))
    }

    fn lent(self: &Arc<Self>, session: Arc<Session>, fresh: bool) -> Lease {
        Lease {
            pool: Arc::clone(self),
            session,
            fresh,
        }
    }

    /// Keeps `session`, evicting the least recently used idle one when the pool is full; with
    /// none idle the session is not kept.
    fn keep(&self, session: &Arc<Session>) {
        let mut sessions = self.sessions();
        if sessions.len() >= MAX_SESSIONS {
            let idle = sessions
                .iter()
                .enumerate()
                .filter(|(_, kept)| Arc::strong_count(kept) == 1)
                .min_by_key(|(_, kept)| {
                    *kept
                        .last_used
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                })
                .map(|(index, _)| index);
            match idle {
                Some(index) => {
                    sessions.remove(index);
                }
                None => return,
            }
        }
        sessions.push(Arc::clone(session));
    }

    fn discard(&self, session: &Arc<Session>) {
        self.sessions().retain(|kept| !Arc::ptr_eq(kept, session));
    }
}

/// A session lent out: kept from eviction while the lease lives.
pub struct Lease {
    pool: Arc<SessionPool>,
    session: Arc<Session>,
    /// The session was loaded for this lease.
    pub fresh: bool,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease")
            .field("session", &self.session)
            .field("fresh", &self.fresh)
            .finish_non_exhaustive()
    }
}

impl Lease {
    pub fn key(&self) -> &SessionKey {
        &self.session.key
    }

    pub fn model(&self) -> &str {
        &self.session.model
    }

    pub fn dimension(&self) -> usize {
        self.session.dimension
    }

    pub fn max_chars(&self) -> usize {
        self.session.max_chars
    }

    pub fn dtype(&self) -> EmbedDtype {
        self.session.dtype
    }

    pub fn metrics(&self) -> EmbedderMetrics {
        self.session.embedder().metrics()
    }

    /// Runs one model call with the session to itself, bound to `token` (cancelling it ends this
    /// call only). A call cut short leaves the session in doubt, so it is discarded.
    pub fn call<T>(
        &self,
        token: &WorkToken,
        run: impl FnOnce(&mut dyn Embedder) -> Result<T, EmbedError>,
    ) -> Result<T, EmbedError> {
        let mut embedder = self.session.embedder();
        embedder.bind(Some(token));
        let result = run(embedder.as_mut());
        embedder.bind(None);
        drop(embedder);
        if matches!(result, Err(EmbedError::Cancelled)) || token.is_cancelled() {
            self.pool.discard(&self.session);
        }
        result
    }
}

/// The loader of a job in a core that keeps its sessions in-process (tests): embedders from the
/// pool, each call bound to the job's token.
#[derive(Debug)]
pub struct PooledLoader {
    pool: Arc<SessionPool>,
    job: Arc<Job>,
}

impl PooledLoader {
    pub fn new(pool: Arc<SessionPool>, job: Arc<Job>) -> PooledLoader {
        PooledLoader { pool, job }
    }
}

impl EmbedderLoader for PooledLoader {
    fn load(&self, request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
        let lease = self.pool.lease(request, &|loading| {
            if loading {
                self.job.set_loading();
            } else {
                self.job.set_running();
            }
        })?;
        Ok(Box::new(Leased {
            lease,
            token: self.job.token.clone(),
        }))
    }
}

/// A kept session lent to one command.
struct Leased {
    lease: Lease,
    token: WorkToken,
}

impl Embedder for Leased {
    fn model(&self) -> &str {
        self.lease.model()
    }

    fn dimension(&self) -> usize {
        self.lease.dimension()
    }

    fn max_chars(&self) -> usize {
        self.lease.max_chars()
    }

    fn dtype(&self) -> EmbedDtype {
        self.lease.dtype()
    }

    fn metrics(&self) -> EmbedderMetrics {
        self.lease.metrics()
    }

    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.lease
            .call(&self.token, |embedder| embedder.embed_documents(texts))
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.lease
            .call(&self.token, |embedder| embedder.embed_query(text))
    }

    /// Calls are bound to the job's token already.
    fn bind(&mut self, _token: Option<&WorkToken>) {}
}

#[cfg(test)]
pub(crate) mod tests;
