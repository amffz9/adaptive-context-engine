//! Embedding (boundary part: model runtime). Calls nothing but `ace-core`.
//!
//! Contract `plans/rust-port/contracts/embeddings.md` section 3: the [`Embedder`] interface, the
//! [`load`] order, [`EmbedError`] and its message texts, the [`EmbedderLoader`] seam the engine
//! depends on, and the fake ([`fake::FakeEmbedder`]). Real-model runtimes are Cargo features added
//! by the bake-off (section 15); a build without one reports every registry model unavailable.

pub mod fake;
pub mod files;

use ace_core::embedding::{FAKE_DIM, embed_model, unknown_model_message};
use std::path::Path;

/// Turns text into vectors. One implementation per runtime, plus the fake. Native resources are
/// released by `Drop` (the oracle's `dispose`).
pub trait Embedder {
    /// Registry name, or `"fake"`.
    fn model(&self) -> &str;
    /// Stored vector width (`store_dim` for registry models, 16 for the CLI fake).
    fn dimension(&self) -> usize;
    /// UTF-16 input limit the store composes texts with (`embedMaxChars`).
    fn max_chars(&self) -> usize;
    /// One vector per text, in order. Applies the model's document prefix and truncation.
    fn embed_documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError>;
    /// Applies the query prefix and truncation (real models; the fake does neither).
    fn embed_query(&mut self, text: &str) -> Result<Vec<f32>, EmbedError>;
}

/// What to load (section 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadRequest<'a> {
    /// Registry name; ignored when `fake`.
    pub model: &'a str,
    /// `ACE_EMBEDDER` is exactly `"fake"`.
    pub fake: bool,
    /// True only for `ace embed`.
    pub allow_download: bool,
    /// The model cache directory (`ace_core::embedding::model_cache_dir`).
    pub cache_dir: &'a Path,
    /// `ACE_THREADS` when set; runtimes may ignore it.
    pub threads: Option<usize>,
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
    /// A registry lookup failed (`resolveEmbedModel` thrown inside the factory, defect D1).
    UnknownModel(String),
    /// Anything else at run time (shape mismatch, runtime error): internal.
    Runtime(String),
}

/// Prefix of every `Unavailable` message (`EMBED_MODEL_UNAVAILABLE`).
pub const EMBED_MODEL_UNAVAILABLE: &str = "embed_model_unavailable:";

impl EmbedError {
    /// The oracle's message text (section 3.1).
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
        }
    }
}

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EmbedError {}

/// Detail of `Unavailable` when no runtime feature is compiled in (deviation 6).
pub const NO_RUNTIME_DETAIL: &str =
    "this build has no embedding runtime (built without any runtime feature)";

/// Loads an embedder (section 3.1 order): the fake without touching the cache or the registry;
/// else the registry entry (`UnknownModel` if absent), the required-file check under
/// `<cache>/<repo>/` (download when allowed), then the runtime chosen at build time.
pub fn load(request: &LoadRequest<'_>) -> Result<Box<dyn Embedder>, EmbedError> {
    if request.fake {
        return Ok(Box::new(fake::FakeEmbedder::new(FAKE_DIM)));
    }
    let model = embed_model(request.model)
        .ok_or_else(|| EmbedError::UnknownModel(request.model.to_string()))?;
    let unavailable = |detail: String| EmbedError::Unavailable {
        model: model.name.to_string(),
        allow_download: request.allow_download,
        detail,
    };
    // Stage 1 has no runtime, so the file set checked is the one the default (quantized) model
    // needs. The bake-off wiring (M3-0b/F1) replaces this with the chosen runtime's model file and
    // fetches missing files when `allow_download` (section 3.5) before this check.
    let required = files::required_files(model, model.quantized_model);
    if let Some(missing) = files::first_missing(request.cache_dir, model, &required) {
        return Err(unavailable(files::missing_file_detail(&missing)));
    }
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
            threads: None,
        }
    }

    #[test]
    fn messages_match_the_oracle() {
        // embeddings.test.mjs "pipeline failures are wrapped as embed_model_unavailable".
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
        // R03: an empty cache names the first missing file, `config.json`.
        let error = load(&request(DEFAULT_EMBED_MODEL, false, false, &dir))
            .err()
            .unwrap();
        let config: PathBuf = dir.join("Snowflake/snowflake-arctic-embed-xs/config.json");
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
        assert_eq!(
            error,
            EmbedError::Unavailable {
                model: DEFAULT_EMBED_MODEL.into(),
                allow_download: true,
                detail: NO_RUNTIME_DETAIL.into(),
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
