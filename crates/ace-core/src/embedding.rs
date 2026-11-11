//! Embedding domain data (pure): the model registry, model resolution, the model cache directory,
//! embed-text composition and UTF-16 truncation.
//!
//! Contract: `plans/rust-port/contracts/embeddings.md` section 2; oracle `src/embeddings.ts`.
//! Signature stubs written by packet M3-0; the behaviour is packet M3-A's.

use std::path::{Path, PathBuf};

/// How a model's token rows become one vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pooling {
    /// Token row 0.
    Cls,
    /// Average of the rows whose attention mask is 1.
    Mean,
}

/// One registry model (section 2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbedModel {
    /// Registry key, what the `embedModel` meta key stores.
    pub name: &'static str,
    /// Hub repository the files come from (`sourceModel ?? name`).
    pub repo: &'static str,
    /// Native output width.
    pub dim: usize,
    /// Stored width (Matryoshka truncation, then re-normalise).
    pub store_dim: usize,
    pub pooling: Pooling,
    pub doc_prefix: &'static str,
    pub query_prefix: &'static str,
    /// Input limit in UTF-16 code units.
    pub max_chars: usize,
    /// Relative to `<cache>/<repo>/`, always fetched.
    pub files: &'static [&'static str],
    /// `onnx/model_quantized.onnx` (transformers.js dtype q8).
    pub quantized_model: &'static str,
    /// `onnx/model.onnx`, for runtimes that cannot run q8.
    pub full_model: &'static str,
}

/// The model used when nothing names one.
pub const DEFAULT_EMBED_MODEL: &str = "Snowflake/snowflake-arctic-embed-xs";
/// Model name of the fake embedder (`ACE_EMBEDDER=fake`).
pub const FAKE_MODEL: &str = "fake";
/// Width of the CLI fake (`createFakeEmbedder(16)`).
pub const FAKE_DIM: usize = 16;
/// The fake's `max_chars`.
pub const FAKE_MAX_CHARS: usize = 800;

const BGE_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
const QUANTIZED_MODEL: &str = "onnx/model_quantized.onnx";
const FULL_MODEL: &str = "onnx/model.onnx";

/// The registry, in the order of the unknown-model message (section 2.1 table).
///
/// M3-0 note: `files` holds the config trio only (plus BAAI's external-weights file, which belongs
/// to its quantized model); the model file itself is `quantized_model` or `full_model`, chosen
/// per runtime (section 3.4: "the file list it requires is `files` with its model file"). M3-A
/// owns this table and may change that reading.
pub static EMBED_MODELS: [EmbedModel; 4] = [
    EmbedModel {
        name: "Snowflake/snowflake-arctic-embed-xs",
        repo: "Snowflake/snowflake-arctic-embed-xs",
        dim: 384,
        store_dim: 384,
        pooling: Pooling::Cls,
        doc_prefix: "",
        query_prefix: BGE_QUERY_PREFIX,
        max_chars: 800,
        files: &["config.json", "tokenizer.json", "tokenizer_config.json"],
        quantized_model: QUANTIZED_MODEL,
        full_model: FULL_MODEL,
    },
    EmbedModel {
        name: "BAAI/bge-small-en-v1.5",
        repo: "onnx-community/bge-small-en-v1.5-ONNX",
        dim: 384,
        store_dim: 384,
        pooling: Pooling::Cls,
        doc_prefix: "",
        query_prefix: BGE_QUERY_PREFIX,
        max_chars: 800,
        files: &[
            "config.json",
            "tokenizer.json",
            "tokenizer_config.json",
            "onnx/model_quantized.onnx_data",
        ],
        quantized_model: QUANTIZED_MODEL,
        full_model: FULL_MODEL,
    },
    EmbedModel {
        name: "nomic-ai/nomic-embed-text-v1.5",
        repo: "nomic-ai/nomic-embed-text-v1.5",
        dim: 768,
        store_dim: 256,
        pooling: Pooling::Mean,
        doc_prefix: "search_document: ",
        query_prefix: "search_query: ",
        max_chars: 800,
        files: &["config.json", "tokenizer.json", "tokenizer_config.json"],
        quantized_model: QUANTIZED_MODEL,
        full_model: FULL_MODEL,
    },
    EmbedModel {
        name: "jinaai/jina-embeddings-v2-base-code",
        repo: "jinaai/jina-embeddings-v2-base-code",
        dim: 768,
        store_dim: 768,
        pooling: Pooling::Mean,
        doc_prefix: "",
        query_prefix: "",
        max_chars: 800,
        files: &["config.json", "tokenizer.json", "tokenizer_config.json"],
        quantized_model: QUANTIZED_MODEL,
        full_model: FULL_MODEL,
    },
];

/// The registry entry named `name` (exact match).
pub fn embed_model(name: &str) -> Option<&'static EmbedModel> {
    let _ = name;
    unimplemented!("M3-A: embedding::embed_model (contract section 2.1)")
}

/// `Unknown embedding model "<name>". Supported: <registry names, comma-separated>`.
pub fn unknown_model_message(name: &str) -> String {
    let _ = name;
    unimplemented!("M3-A: embedding::unknown_model_message (contract section 2.2)")
}

/// `resolveEmbedModel` (section 2.2): the first non-empty of the trimmed `explicit` and
/// `env_value`, else the default; `Err(unknown_model_message(..))` for a name not in the registry.
pub fn resolve_embed_model(
    explicit: Option<&str>,
    env_value: Option<&str>,
) -> Result<&'static EmbedModel, String> {
    let _ = (explicit, env_value);
    Err("unimplemented: embedding::resolve_embed_model (M3-A, contract section 2.2)".to_string())
}

/// `defaultModelCacheDir` (section 2.3), pure: `ace_model_cache` when non-empty (resolved against
/// `cwd`), else `<home>/.cache/ace/models` with `<home>` the non-empty `home` (resolved against
/// `cwd`), else `password_home`.
///
/// M3-0 note: the contract writes `model_cache_dir(env)`; `ace-core` cannot see the engine's
/// `location::Env` or read the password database, so the caller passes the three values in.
pub fn model_cache_dir(
    cwd: &Path,
    ace_model_cache: Option<&str>,
    home: Option<&str>,
    password_home: Option<&str>,
) -> PathBuf {
    let _ = (cwd, ace_model_cache, home, password_home);
    unimplemented!("M3-A: embedding::model_cache_dir (contract section 2.3)")
}

/// `buildEmbedText` (section 2.4): `"<kind> <name> <signature>\n<doc or empty>\n<path>"`, then
/// [`truncate_utf16`] to `max_chars`.
pub fn build_embed_text(
    kind: &str,
    name: &str,
    signature: &str,
    doc_comment: Option<&str>,
    relative_path: &str,
    max_chars: usize,
) -> String {
    let _ = (kind, name, signature, doc_comment, relative_path, max_chars);
    unimplemented!("M3-A: embedding::build_embed_text (contract section 2.4)")
}

/// `truncateText` (section 2.4): the first `max` UTF-16 code units; a high surrogate left alone
/// at the end becomes U+FFFD.
pub fn truncate_utf16(text: &str, max: usize) -> String {
    let _ = (text, max);
    unimplemented!("M3-A: embedding::truncate_utf16 (contract section 2.4)")
}
