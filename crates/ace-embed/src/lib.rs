//! Embedding (boundary part: model runtime). Calls nothing but `ace-core`.
//!
//! The [`Embedder`] interface, the [`load`] order, [`EmbedError`] and its message texts, the
//! [`EmbedderLoader`] seam the engine depends on, and the fake ([`fake::FakeEmbedder`]).
//! Real-model runtimes are Cargo features; a build without one reports every registry model
//! unavailable.

// Library code returns errors and leaves printing to the front end (docs/code-standards.md).
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![warn(clippy::print_stdout, clippy::print_stderr)]

pub mod dll_dirs;
#[cfg(feature = "download")]
pub mod download;
pub mod fake;
pub mod files;
#[cfg(feature = "onnx-common")]
pub mod pipeline;
pub mod resolve;
#[cfg(feature = "runtime-ort")]
pub mod runtime_ort;

use ace_core::embedding::{EmbedDevice, EmbedDtype, FAKE_DIM, embed_model, unknown_model_message};
use ace_core::work::WorkToken;
use std::path::Path;

/// Cumulative timing of the work one embedder instance performed.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EmbedderMetrics {
    /// Tokenisation plus model execution.
    pub inference_ms: f64,
    /// Pooling, truncation and normalisation.
    pub post_process_ms: f64,
}

/// Turns text into vectors. One implementation per runtime, plus the fake. Native resources are
/// released by `Drop`.
pub trait Embedder: Send {
    /// Registry name, or `"fake"`.
    fn model(&self) -> &str;
    /// Stored vector width (`store_dim` for registry models, 16 for the CLI fake).
    fn dimension(&self) -> usize;
    /// UTF-16 input limit the store composes texts with (`embedMaxChars`).
    fn max_chars(&self) -> usize;
    /// Numeric precision of the model (part of the vector-cache identity; the fake echoes the
    /// requested one).
    fn dtype(&self) -> EmbedDtype {
        EmbedDtype::Q8
    }
    /// Cumulative timing so far (zero for the fake).
    fn metrics(&self) -> EmbedderMetrics {
        EmbedderMetrics::default()
    }
    /// One vector per text, in order. Applies the model's document prefix and truncation.
    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError>;
    /// Applies the query prefix and truncation (real models; the fake does neither).
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError>;
    /// Binds the embedder to one piece of work, or unbinds it (`None`). While bound, each model
    /// call registers its own termination handle with the token for the call's length, so
    /// cancelling ends the call in progress, which then fails with [`EmbedError::Cancelled`]; a
    /// call that has ended is never reached. Default: calls run to their end (the engine still
    /// checks the token between calls).
    fn bind(&mut self, _token: Option<&WorkToken>) {}
}

/// Download settings, carried by the request rather than read from the process environment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Network {
    /// `ACE_HF_ENDPOINT`: the Hub base URL (default `https://huggingface.co`).
    pub endpoint: Option<String>,
    /// The first of `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY` (either case) that is set.
    pub proxy: Option<String>,
    /// `NO_PROXY`: comma-separated hosts or suffixes that bypass the proxy (`*` for all).
    pub no_proxy: Option<String>,
}

/// What to load.
#[derive(Clone, Copy)]
pub struct LoadRequest<'a> {
    /// Registry name; ignored when `fake`.
    pub model: &'a str,
    /// `ACE_EMBEDDER` is exactly `"fake"`.
    pub fake: bool,
    /// True only for `ace embed`.
    pub allow_download: bool,
    /// The user model cache directory (`ace_core::embedding::model_cache_dir`).
    pub cache_dir: &'a Path,
    /// `ACE_MODEL_CACHE` was set, so only `cache_dir` is used.
    pub explicit_cache: bool,
    /// `<root>/.ace/models` in repo-local mode ([`resolve`]).
    pub repo_models: Option<&'a Path>,
    /// Called once per operation the environment refused while finding the model.
    pub on_blocked: Option<&'a dyn Fn(&resolve::Blocked)>,
    /// Download endpoint and proxy (`None`: the Hub, no proxy).
    pub network: Option<&'a Network>,
    /// `ACE_THREADS` when set; runtimes may ignore it.
    pub threads: Option<usize>,
    /// Inference device (`--device`, `.ace.json` `embedDevice`, `ACE_EMBED_DEVICE`).
    pub device: EmbedDevice,
    /// Model precision; selects the ONNX file and enters the vector-cache identity.
    pub dtype: EmbedDtype,
    /// Called with one `[ace] downloading <repo>/<file> (<MB> MB)...` line per fetched file;
    /// the engine routes it to stderr unless `--quiet`.
    pub on_download: Option<&'a dyn Fn(&str)>,
}

impl std::fmt::Debug for LoadRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadRequest")
            .field("model", &self.model)
            .field("fake", &self.fake)
            .field("allow_download", &self.allow_download)
            .field("cache_dir", &self.cache_dir)
            .field("threads", &self.threads)
            .field("device", &self.device)
            .field("dtype", &self.dtype)
            .finish_non_exhaustive()
    }
}

/// Why an embedder could not be loaded or run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedError {
    /// The model could not be loaded: files missing and downloads off, download failed, no
    /// runtime compiled in, or the runtime rejected the model. `detail` is free text.
    Unavailable {
        model: String,
        allow_download: bool,
        detail: String,
    },
    /// A registry lookup failed (the model name is not in the registry).
    UnknownModel(String),
    /// Anything else at run time (shape mismatch, runtime error): internal.
    Runtime(String),
    /// The call was terminated because its work token was cancelled.
    Cancelled,
}

/// Prefix of every `Unavailable` message (`EMBED_MODEL_UNAVAILABLE`).
pub const EMBED_MODEL_UNAVAILABLE: &str = "embed_model_unavailable:";

impl EmbedError {
    /// Gives a failure met while loading the model files or opening the runtime its load
    /// context: a [`Runtime`](EmbedError::Runtime) error becomes `Unavailable` with the same
    /// text as `detail`; any other variant is kept.
    #[must_use]
    pub fn while_loading(self, model: &str, allow_download: bool) -> EmbedError {
        match self {
            EmbedError::Runtime(detail) => EmbedError::Unavailable {
                model: model.to_string(),
                allow_download,
                detail,
            },
            other => other,
        }
    }

    /// The message text.
    pub fn message(&self) -> String {
        match self {
            EmbedError::Unavailable {
                model,
                allow_download,
                detail,
            } => {
                let hint = if *allow_download {
                    "check network access to huggingface.co"
                } else {
                    "run with downloads enabled to fetch it"
                };
                format!("{EMBED_MODEL_UNAVAILABLE} {model} could not be loaded ({hint}): {detail}")
            }
            EmbedError::UnknownModel(name) => unknown_model_message(name),
            EmbedError::Runtime(message) => message.clone(),
            EmbedError::Cancelled => "cancelled".to_string(),
        }
    }
}

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EmbedError {}

/// Detail of `Unavailable` when no runtime feature is compiled in.
pub const NO_RUNTIME_DETAIL: &str =
    "this build has no embedding runtime (built without any runtime feature)";

/// Loads an embedder, in this order: the fake without touching the cache or the registry; else the
/// registry entry (`UnknownModel` if absent), the required-file check under `<cache>/<repo>/`
/// (download when allowed), then the runtime chosen at build time.
pub fn load(request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
    if request.fake {
        return Ok(Box::new(
            fake::FakeEmbedder::new(FAKE_DIM).with_dtype(request.dtype),
        ));
    }
    let model = embed_model(request.model)
        .ok_or_else(|| EmbedError::UnknownModel(request.model.to_string()))?;
    let unavailable = |detail: String| EmbedError::Unavailable {
        model: model.name.to_string(),
        allow_download: request.allow_download,
        detail,
    };
    let model_file = request.dtype.model_file(model);
    let required = files::required_files(model, model_file);
    let resolved = resolve::resolve(
        model,
        &required,
        &resolve::ModelSources {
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
    let request = &LoadRequest {
        cache_dir: &resolved.dir,
        ..*request
    };
    if let Some(missing) = files::first_missing(request.cache_dir, model, &required) {
        #[cfg(feature = "download")]
        if request.allow_download {
            let notify: &dyn Fn(&str) = request.on_download.unwrap_or(&|_| {});
            download::fetch_missing(
                request.cache_dir,
                model,
                &required,
                request.network.unwrap_or(&Network::default()),
                notify,
            )
            .map_err(|error| error.while_loading(model.name, request.allow_download))?;
        } else {
            return Err(unavailable(files::missing_file_detail(&missing)));
        }
        #[cfg(not(feature = "download"))]
        return Err(unavailable(files::missing_file_detail(&missing)));
    }
    #[cfg(feature = "runtime-ort")]
    {
        let path = files::model_file_path(request.cache_dir, model, model_file);
        runtime_ort::load(model, request, &path)
            .map_err(|error| error.while_loading(model.name, request.allow_download))
    }
    #[cfg(not(feature = "runtime-ort"))]
    Err(unavailable(NO_RUNTIME_DETAIL.to_string()))
}

/// The seam the engine loads embedders through, so tests can count or fake loads.
pub trait EmbedderLoader {
    fn load(&self, request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError>;
}

/// The production loader: [`load`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DefaultLoader;

impl EmbedderLoader for DefaultLoader {
    fn load(&self, request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
        load(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ace_core::embedding::DEFAULT_EMBED_MODEL;
    use std::path::PathBuf;

    const SUPPORTED: &str = "Supported: Snowflake/snowflake-arctic-embed-xs, BAAI/bge-small-en-v1.5, nomic-ai/nomic-embed-text-v1.5, jinaai/jina-embeddings-v2-base-code";

    fn request<'a>(model: &'a str, fake: bool, allow: bool, dir: &'a Path) -> LoadRequest<'a> {
        LoadRequest {
            model,
            fake,
            allow_download: allow,
            cache_dir: dir,
            explicit_cache: false,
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
    fn messages_match_the_oracle() {
        let offline = EmbedError::Unavailable {
            model: DEFAULT_EMBED_MODEL.into(),
            allow_download: false,
            detail: "ENOTFOUND huggingface.co".into(),
        };
        assert!(offline.message().starts_with("embed_model_unavailable:"));
        assert_eq!(
            offline.message(),
            "embed_model_unavailable: Snowflake/snowflake-arctic-embed-xs could not be loaded (run with downloads enabled to fetch it): ENOTFOUND huggingface.co"
        );
        let online = EmbedError::Unavailable {
            model: "BAAI/bge-small-en-v1.5".into(),
            allow_download: true,
            detail: "boom".into(),
        };
        assert_eq!(
            online.message(),
            "embed_model_unavailable: BAAI/bge-small-en-v1.5 could not be loaded (check network access to huggingface.co): boom"
        );
        assert_eq!(
            EmbedError::UnknownModel("fake".into()).message(),
            format!("Unknown embedding model \"fake\". {SUPPORTED}")
        );
        assert_eq!(
            EmbedError::Runtime("bad shape".into()).message(),
            "bad shape"
        );
        assert_eq!(EmbedError::Runtime("x".into()).to_string(), "x");
    }

    #[test]
    fn fake_load_never_touches_the_filesystem() {
        // A cache path that cannot exist and a model name not in the registry.
        let dir = Path::new("/nonexistent/\u{0}/cache");
        let embedder = load(&request("not-a-model", true, false, dir)).unwrap();
        assert_eq!(embedder.model(), "fake");
        assert_eq!(embedder.dimension(), 16);
        assert_eq!(embedder.max_chars(), 800);
        assert!(!dir.exists());
        let through_loader = DefaultLoader
            .load(&request(DEFAULT_EMBED_MODEL, true, true, dir))
            .unwrap();
        assert_eq!(through_loader.model(), "fake");
    }

    #[test]
    fn unknown_model_and_missing_files() {
        let dir = std::env::temp_dir().join(format!("ace-embed-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let error = load(&request("fake", false, false, &dir)).err().unwrap();
        assert_eq!(error, EmbedError::UnknownModel("fake".into()));
        assert_eq!(
            error.message(),
            format!("Unknown embedding model \"fake\". {SUPPORTED}")
        );
        // An empty cache names the first missing file, `config.json`.
        let error = load(&request(DEFAULT_EMBED_MODEL, false, false, &dir))
            .err()
            .unwrap();
        let config: PathBuf = dir
            .join("Snowflake")
            .join("snowflake-arctic-embed-xs")
            .join("config.json");
        assert_eq!(
            error,
            EmbedError::Unavailable {
                model: DEFAULT_EMBED_MODEL.into(),
                allow_download: false,
                detail: format!("model file not found: {}", config.display()),
            }
        );
        assert_eq!(
            error.message(),
            format!(
                "embed_model_unavailable: Snowflake/snowflake-arctic-embed-xs could not be loaded (run with downloads enabled to fetch it): model file not found: {}",
                config.display()
            )
        );
        // Every file present: a build without a runtime still reports the model unavailable.
        let model = embed_model(DEFAULT_EMBED_MODEL).unwrap();
        for file in files::required_files(model, model.quantized_model) {
            let path = files::model_file_path(&dir, model, file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        let error = load(&request(DEFAULT_EMBED_MODEL, false, true, &dir))
            .err()
            .unwrap();
        // With every file present nothing is downloaded (this test has no network).
        #[cfg(not(feature = "runtime-ort"))]
        assert_eq!(
            error,
            EmbedError::Unavailable {
                model: DEFAULT_EMBED_MODEL.into(),
                allow_download: true,
                detail: NO_RUNTIME_DETAIL.into(),
            }
        );
        // With a runtime the placeholder files are rejected by the tokenizer.
        #[cfg(feature = "runtime-ort")]
        assert!(matches!(
            &error,
            EmbedError::Unavailable { detail, .. } if detail.starts_with("tokenizer.json")
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fake_echoes_the_requested_dtype() {
        let dir = Path::new("/unused");
        let mut req = request("x", true, false, dir);
        req.dtype = EmbedDtype::Fp16;
        assert_eq!(load(&req).unwrap().dtype(), EmbedDtype::Fp16);
        assert_eq!(
            load(&request("x", true, false, dir)).unwrap().dtype(),
            EmbedDtype::Q8
        );
    }
}
