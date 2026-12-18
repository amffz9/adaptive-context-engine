//! SessionPool's example rows (the worker's rows that need its pipes are in `embed_link`).

use super::*;
use crate::jobs::{Jobs, Timing};
use std::sync::atomic::AtomicUsize;

pub(crate) fn request(fake: bool, model: &'static str) -> LoadRequest<'static> {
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

/// A pool whose loads give the fake embedder and are counted.
fn counting_pool() -> (Arc<SessionPool>, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let load: Arc<Load> = {
        let count = Arc::clone(&count);
        Arc::new(move |request: &LoadRequest<'_>| {
            count.fetch_add(1, Ordering::SeqCst);
            ace_embed::load(&LoadRequest {
                fake: true,
                ..*request
            })
        })
    };
    (Arc::new(SessionPool::with_load(load)), count)
}

/// A scratch model cache holding arctic's files (empty but present), removed on drop.
pub(crate) struct ModelDir(PathBuf);

impl ModelDir {
    pub(crate) const MODEL: &'static str = "Snowflake/snowflake-arctic-embed-xs";

    pub(crate) fn new(name: &str) -> ModelDir {
        let dir = std::env::temp_dir().join(format!("ace-pool-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let model = embed_model(Self::MODEL).unwrap();
        for file in ace_embed::files::required_files(model, EmbedDtype::Q8.model_file(model)) {
            let path = ace_embed::files::model_file_path(&dir, model, file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        ModelDir(dir)
    }

    fn model_file(&self) -> PathBuf {
        let model = embed_model(Self::MODEL).unwrap();
        ace_embed::files::model_file_path(&self.0, model, EmbedDtype::Q8.model_file(model))
    }

    pub(crate) fn request(&self) -> LoadRequest<'_> {
        LoadRequest {
            cache_dir: &self.0,
            ..request(false, Self::MODEL)
        }
    }
}

impl Drop for ModelDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn one_load_serves_every_job_with_the_same_key() {
    let jobs = Jobs::new(4, Timing::default());
    let pool = Arc::new(SessionPool::default());
    let first = PooledLoader::new(Arc::clone(&pool), jobs.register(&["query".into()]).unwrap());
    let second = PooledLoader::new(Arc::clone(&pool), jobs.register(&["query".into()]).unwrap());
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

/// Row: a key that differs only in `model_file` (the file was replaced) is a new load.
#[test]
fn a_replaced_model_file_is_a_new_load() {
    let models = ModelDir::new("replaced");
    let (pool, count) = counting_pool();
    let first = pool.lease(&models.request(), &|_| {}).unwrap();
    assert!(first.fresh);
    drop(first);
    let again = pool.lease(&models.request(), &|_| {}).unwrap();
    assert!(!again.fresh);
    drop(again);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    std::fs::write(models.model_file(), b"a longer model file").unwrap();
    let replaced = pool.lease(&models.request(), &|_| {}).unwrap();
    assert!(replaced.fresh);
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[test]
fn a_missing_model_fails_like_a_load_and_keeps_nothing() {
    let jobs = Jobs::new(4, Timing::default());
    let pool = Arc::new(SessionPool::default());
    let loader = PooledLoader::new(Arc::clone(&pool), jobs.register(&["query".into()]).unwrap());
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

/// A failed load is answered from memory with the same error, except for a load that may
/// download.
#[test]
fn a_failed_load_is_remembered() {
    let models = ModelDir::new("failed");
    let count = Arc::new(AtomicUsize::new(0));
    let load: Arc<Load> = {
        let count = Arc::clone(&count);
        Arc::new(move |_: &LoadRequest<'_>| {
            count.fetch_add(1, Ordering::SeqCst);
            Err(EmbedError::Runtime("the runtime rejected the model".into()))
        })
    };
    let pool = Arc::new(SessionPool::with_load(load));
    let first = pool.lease(&models.request(), &|_| {}).unwrap_err();
    let second = pool.lease(&models.request(), &|_| {}).unwrap_err();
    assert_eq!(first, second);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let downloading = LoadRequest {
        allow_download: true,
        ..models.request()
    };
    pool.lease(&downloading, &|_| {}).unwrap_err();
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(pool.is_empty());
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

/// Each call is bound to the token it is given: cancelling one call's token leaves another
/// call on another lease of the same session alone.
#[test]
fn a_call_is_bound_to_its_own_token() {
    let (pool, _) = counting_pool();
    let a = pool.lease(&request(true, "fake"), &|_| {}).unwrap();
    let b = pool.lease(&request(true, "fake"), &|_| {}).unwrap();
    let (token_a, token_b) = (WorkToken::new(), WorkToken::new());
    assert!(
        a.call(&token_a, |embedder| embedder.embed_query("x"))
            .is_ok()
    );
    // A's call has returned; cancelling its token now reaches nothing.
    token_a.cancel();
    assert!(
        b.call(&token_b, |embedder| embedder.embed_query("y"))
            .is_ok()
    );
    assert_eq!(pool.len(), 1);
}
