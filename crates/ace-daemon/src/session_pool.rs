//! SessionPool: loaded embedders kept between jobs (in the host until step 1.6 moves them into a
//! worker child).
//!
//! A session is one loaded embedder, named by a [`SessionKey`]: the directory its files resolve
//! to, the model, precision, device, thread count, and the model file's length and modification
//! time, so a replaced file loads afresh. At most [`MAX_SESSIONS`] are kept; a new one evicts the
//! least recently used idle one, and when none is idle the new one serves its job only. Each
//! model call has the session to itself and is bound to the calling job's token, so cancelling
//! the job ends that call only; a session whose call was cut short is discarded, not reused.

use crate::jobs::Job;
use ace_core::embedding::{EmbedDevice, EmbedDtype, embed_model};
use ace_core::work::WorkToken;
use ace_embed::{EmbedError, Embedder, EmbedderLoader, EmbedderMetrics, LoadRequest};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime};

/// Sessions kept at once.
pub const MAX_SESSIONS: usize = 2;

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

/// How a session is loaded: `ace_embed::load`, or a test's own embedder.
pub type Load = dyn Fn(&LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> + Send + Sync;

/// Loaded sessions.
#[derive(Default)]
pub struct SessionPool {
    sessions: Mutex<Vec<Arc<Session>>>,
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

    /// The session for `request`, loading it through `ace_embed::load` when absent (`job` is
    /// `loading` meanwhile). One load per key: a job that needs a key being loaded waits for it.
    fn session(&self, request: &LoadRequest<'_>, job: &Job) -> Result<Arc<Session>, EmbedError> {
        let key = session_key(request)?;
        if let Some(session) = self.find(&key) {
            return Ok(session);
        }
        let _loading = self.loading.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(session) = self.find(&key) {
            return Ok(session);
        }
        job.set_loading();
        // Refused reads were reported while resolving the key.
        let request_without_report = LoadRequest {
            on_blocked: None,
            ..*request
        };
        let loaded = match &self.load {
            Some(load) => load(&request_without_report),
            None => ace_embed::load(&request_without_report),
        };
        job.set_running();
        let embedder = loaded?;
        self.loads.fetch_add(1, Ordering::Relaxed);
        let session = Arc::new(Session {
            // A download (never for a lookup) may have created the model file meanwhile.
            key: session_key(&LoadRequest {
                on_blocked: None,
                ..*request
            })
            .unwrap_or(key),
            model: embedder.model().to_string(),
            dimension: embedder.dimension(),
            max_chars: embedder.max_chars(),
            dtype: embedder.dtype(),
            embedder: Mutex::new(embedder),
            last_used: Mutex::new(Instant::now()),
        });
        self.keep(&session);
        Ok(session)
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

/// The loader a job's command uses: embedders from the pool, each call bound to the job's token.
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
        let session = self.pool.session(request, &self.job)?;
        Ok(Box::new(Leased {
            pool: Arc::clone(&self.pool),
            session,
            token: self.job.token.clone(),
        }))
    }
}

/// A kept session lent to one command.
struct Leased {
    pool: Arc<SessionPool>,
    session: Arc<Session>,
    token: WorkToken,
}

impl Leased {
    /// Runs one model call with the session to itself, bound to the job's token.
    fn call<T>(
        &mut self,
        run: impl FnOnce(&mut dyn Embedder) -> Result<T, EmbedError>,
    ) -> Result<T, EmbedError> {
        let mut embedder = self.session.embedder();
        embedder.bind(Some(&self.token));
        let result = run(embedder.as_mut());
        embedder.bind(None);
        drop(embedder);
        if matches!(result, Err(EmbedError::Cancelled)) || self.token.is_cancelled() {
            // A call cut short may leave the session in doubt: never reuse it.
            self.pool.discard(&self.session);
        }
        result
    }
}

impl Embedder for Leased {
    fn model(&self) -> &str {
        &self.session.model
    }

    fn dimension(&self) -> usize {
        self.session.dimension
    }

    fn max_chars(&self) -> usize {
        self.session.max_chars
    }

    fn dtype(&self) -> EmbedDtype {
        self.session.dtype
    }

    fn metrics(&self) -> EmbedderMetrics {
        self.session.embedder().metrics()
    }

    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.call(|embedder| embedder.embed_documents(texts))
    }

    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError> {
        self.call(|embedder| embedder.embed_query(text))
    }

    /// Calls are bound to the job's token already.
    fn bind(&mut self, _token: Option<&WorkToken>) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{Jobs, Timing};

    fn request(fake: bool, model: &'static str) -> LoadRequest<'static> {
        LoadRequest {
            model,
            fake,
            allow_download: false,
            cache_dir: Path::new("/nonexistent-ace-models"),
            explicit_cache: true,
            repo_models: None,
            on_blocked: None,
            network: None,
            threads: None,
            device: EmbedDevice::Cpu,
            dtype: EmbedDtype::Q8,
            on_download: None,
        }
    }

    #[test]
    fn one_load_serves_every_job_with_the_same_key() {
        let jobs = Jobs::new(4, Timing::default());
        let pool = Arc::new(SessionPool::default());
        let first = PooledLoader::new(Arc::clone(&pool), jobs.register(&["query".into()]).unwrap());
        let second =
            PooledLoader::new(Arc::clone(&pool), jobs.register(&["query".into()]).unwrap());
        let a = first
            .load(&request(true, "fake"))
            .unwrap()
            .embed_query("x")
            .unwrap();
        let b = second
            .load(&request(true, "fake"))
            .unwrap()
            .embed_query("x")
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(pool.loads(), 1);
        assert_eq!(pool.len(), 1);
        // Another precision is another session.
        let fp32 = LoadRequest {
            dtype: EmbedDtype::Fp32,
            ..request(true, "fake")
        };
        first.load(&fp32).unwrap();
        assert_eq!(pool.loads(), 2);
    }

    #[test]
    fn a_missing_model_fails_like_a_load_and_keeps_nothing() {
        let jobs = Jobs::new(4, Timing::default());
        let pool = Arc::new(SessionPool::default());
        let loader =
            PooledLoader::new(Arc::clone(&pool), jobs.register(&["query".into()]).unwrap());
        let pooled = loader
            .load(&request(false, "Snowflake/snowflake-arctic-embed-xs"))
            .err()
            .unwrap();
        let direct = ace_embed::load(&request(false, "Snowflake/snowflake-arctic-embed-xs"))
            .err()
            .unwrap();
        assert_eq!(pooled, direct);
        assert!(pool.is_empty());
        assert_eq!(
            loader.load(&request(false, "nope")).err(),
            Some(EmbedError::UnknownModel("nope".into()))
        );
    }

    #[test]
    fn a_cancelled_job_discards_the_session_it_used() {
        let jobs = Jobs::new(4, Timing::default());
        let pool = Arc::new(SessionPool::default());
        let job = jobs.register(&["query".into()]).unwrap();
        let loader = PooledLoader::new(Arc::clone(&pool), Arc::clone(&job));
        let mut embedder = loader.load(&request(true, "fake")).unwrap();
        assert_eq!(pool.len(), 1);
        jobs.cancel(job.id);
        let _ = embedder.embed_query("x");
        assert!(pool.is_empty());
    }
}
