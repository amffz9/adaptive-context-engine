//! Embedding domain data (pure): the model registry, model resolution, the model cache directory,
//! embed-text composition and UTF-16 truncation.
//!
//! Contract: `plans/rust-port/contracts/embeddings.md` section 2; oracle `src/embeddings.ts`.

use crate::text::{js_trim, utf16_len};
use std::path::{Component, Path, PathBuf};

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
/// `files` holds the config trio (plus BAAI's external-weights file, which belongs to its
/// quantized model only); the model file itself is `quantized_model` or `full_model`, chosen per
/// runtime (section 3.4: "the file list it requires is `files` with its model file").
/// `ace_embed::files::required_files` composes the list.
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
    EMBED_MODELS.iter().find(|model| model.name == name)
}

/// `Unknown embedding model "<name>". Supported: <registry names, comma-separated>`.
pub fn unknown_model_message(name: &str) -> String {
    let supported: Vec<&str> = EMBED_MODELS.iter().map(|model| model.name).collect();
    format!(
        "Unknown embedding model \"{name}\". Supported: {}",
        supported.join(", ")
    )
}

/// `resolveEmbedModel` (section 2.2): the first non-empty of the trimmed `explicit` and
/// `env_value`, else the default; `Err(unknown_model_message(..))` for a name not in the registry.
pub fn resolve_embed_model(
    explicit: Option<&str>,
    env_value: Option<&str>,
) -> Result<&'static EmbedModel, String> {
    let name = [explicit, env_value]
        .into_iter()
        .flatten()
        .map(js_trim)
        .find(|value| !value.is_empty())
        .unwrap_or(DEFAULT_EMBED_MODEL);
    embed_model(name).ok_or_else(|| unknown_model_message(name))
}

/// `defaultModelCacheDir` (section 2.3), pure: `ace_model_cache` when non-empty (resolved against
/// `cwd`), else `<home>/.cache/ace/models` with `<home>` the non-empty `home` (resolved against
/// `cwd`), else `password_home` (else `/`).
///
/// The contract writes `model_cache_dir(env)`; `ace-core` cannot see the engine's
/// `location::Env` or read the password database, so the caller passes the three values in.
pub fn model_cache_dir(
    cwd: &Path,
    ace_model_cache: Option<&str>,
    home: Option<&str>,
    password_home: Option<&str>,
) -> PathBuf {
    fn non_empty(value: Option<&str>) -> Option<&str> {
        value.filter(|value| !value.is_empty())
    }
    if let Some(cache) = non_empty(ace_model_cache) {
        return resolve(cwd, Path::new(cache));
    }
    let home = non_empty(home).or(non_empty(password_home)).unwrap_or("/");
    resolve(
        cwd,
        &Path::new(home).join(".cache").join("ace").join("models"),
    )
}

/// `path.resolve(cwd, path)`: joined, then `.` and `..` removed lexically.
fn resolve(cwd: &Path, path: &Path) -> PathBuf {
    let joined = cwd.join(path);
    let mut resolved = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if resolved.parent().is_some() {
                    resolved.pop();
                }
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    if resolved.as_os_str().is_empty() {
        resolved.push("/");
    }
    resolved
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
    let text = format!(
        "{kind} {name} {signature}\n{}\n{relative_path}",
        doc_comment.unwrap_or("")
    );
    if utf16_len(&text) <= max_chars {
        text
    } else {
        truncate_utf16(&text, max_chars)
    }
}

/// `truncateText` (section 2.4): the first `max` UTF-16 code units; a high surrogate left alone
/// at the end becomes U+FFFD.
pub fn truncate_utf16(text: &str, max: usize) -> String {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > max {
            let mut cut = text[..index].to_string();
            if units < max {
                // Only the high surrogate of `ch` fits: JavaScript keeps it as a lone surrogate,
                // which UTF-8 encoding and the fake's tokeniser both treat as U+FFFD.
                cut.push('\u{FFFD}');
            }
            return cut;
        }
        units += width;
    }
    text.to_string()
}

// ── Device, dtype and batch options (oracle commit ebfa18c) ──────────────────────────────

/// ONNX execution device (`EMBED_DEVICES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmbedDevice {
    Auto,
    #[default]
    Cpu,
    Gpu,
    Webgpu,
    Cuda,
    Dml,
    Coreml,
}

/// Every device name, in the oracle's order.
pub const EMBED_DEVICES: [EmbedDevice; 7] = [
    EmbedDevice::Auto,
    EmbedDevice::Cpu,
    EmbedDevice::Gpu,
    EmbedDevice::Webgpu,
    EmbedDevice::Cuda,
    EmbedDevice::Dml,
    EmbedDevice::Coreml,
];

impl EmbedDevice {
    pub fn name(self) -> &'static str {
        match self {
            EmbedDevice::Auto => "auto",
            EmbedDevice::Cpu => "cpu",
            EmbedDevice::Gpu => "gpu",
            EmbedDevice::Webgpu => "webgpu",
            EmbedDevice::Cuda => "cuda",
            EmbedDevice::Dml => "dml",
            EmbedDevice::Coreml => "coreml",
        }
    }
}

/// Model precision (`EMBED_DTYPES`). Part of the vector-cache identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmbedDtype {
    #[default]
    Q8,
    Fp16,
    Fp32,
}

/// Every dtype, in the oracle's order.
pub const EMBED_DTYPES: [EmbedDtype; 3] = [EmbedDtype::Q8, EmbedDtype::Fp16, EmbedDtype::Fp32];

impl EmbedDtype {
    pub fn name(self) -> &'static str {
        match self {
            EmbedDtype::Q8 => "q8",
            EmbedDtype::Fp16 => "fp16",
            EmbedDtype::Fp32 => "fp32",
        }
    }

    /// The ONNX file of `model` for this precision (transformers.js: `model_quantized`,
    /// `model_fp16`, `model`).
    pub fn model_file(self, model: &EmbedModel) -> &'static str {
        match self {
            EmbedDtype::Q8 => model.quantized_model,
            EmbedDtype::Fp16 => "onnx/model_fp16.onnx",
            EmbedDtype::Fp32 => model.full_model,
        }
    }
}

/// Parses a dtype name exactly (no trimming; `resolve_embed_dtype` trims and lower-cases).
pub fn parse_embed_dtype(name: &str) -> Option<EmbedDtype> {
    EMBED_DTYPES.into_iter().find(|d| d.name() == name)
}

fn resolve_choice<T: Copy>(
    kind: &str,
    explicit: Option<&str>,
    env_value: Option<&str>,
    default: T,
    all: &[T],
    name_of: impl Fn(T) -> &'static str,
) -> Result<T, String> {
    let resolved = [explicit, env_value]
        .into_iter()
        .flatten()
        .map(|value| crate::text::js_lower(js_trim(value)))
        .find(|value| !value.is_empty());
    let Some(resolved) = resolved else {
        return Ok(default);
    };
    all.iter()
        .copied()
        .find(|item| name_of(*item) == resolved)
        .ok_or_else(|| {
            let supported: Vec<&str> = all.iter().map(|item| name_of(*item)).collect();
            format!(
                "Unknown embedding {kind} \"{resolved}\". Supported: {}",
                supported.join(", ")
            )
        })
}

/// `resolveEmbedDevice`: the first non-empty (trimmed, lower-cased) of `explicit`, `env_value`
/// (`ACE_EMBED_DEVICE`), else `cpu`; an unknown name is `Unknown embedding device "<n>". Supported: ...`.
pub fn resolve_embed_device(
    explicit: Option<&str>,
    env_value: Option<&str>,
) -> Result<EmbedDevice, String> {
    resolve_choice(
        "device",
        explicit,
        env_value,
        EmbedDevice::Cpu,
        &EMBED_DEVICES,
        EmbedDevice::name,
    )
}

/// `resolveEmbedDtype` (`ACE_EMBED_DTYPE`), default `q8`.
pub fn resolve_embed_dtype(
    explicit: Option<&str>,
    env_value: Option<&str>,
) -> Result<EmbedDtype, String> {
    resolve_choice(
        "dtype",
        explicit,
        env_value,
        EmbedDtype::Q8,
        &EMBED_DTYPES,
        EmbedDtype::name,
    )
}

/// Inference batch size: a fixed count or `auto` (benchmark and pick).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchSize {
    Fixed(usize),
    Auto,
}

/// Default inference batch. The contract's 1 (section 3.2) is slowest on CPU; on a 16-thread CPU
/// 16 embedded 2.6x faster and 8 to 32 were within 10% of the best (`ace benchmark`, deviations.md).
pub const DEFAULT_EMBED_BATCH_SIZE: usize = 16;
/// Default SQLite write batch (`DEFAULT_VECTOR_WRITE_BATCH_SIZE`).
pub const DEFAULT_WRITE_BATCH_SIZE: usize = 4096;

/// `parsePositiveInteger`: an integer from 1 to 4096 given as JSON number or string, else the
/// usage message `<label> must be an integer from 1 to 4096`. `value` is the textual form
/// (`Number(String(v))`: JavaScript `Number` accepts surrounding whitespace, `1e2`, `0x10`).
pub fn parse_positive_integer(value: &str, label: &str) -> Result<usize, String> {
    let message = || format!("{label} must be an integer from 1 to 4096");
    let parsed = crate::text::js_number(value);
    if parsed.fract() != 0.0 || !(1.0..=4096.0).contains(&parsed) {
        return Err(message());
    }
    Ok(parsed as usize)
}

/// `resolveCliBatchSize` value parsing: `auto` (any case, trimmed) or a positive integer.
pub fn parse_batch_size(value: &str, label: &str) -> Result<BatchSize, String> {
    if js_trim(value).eq_ignore_ascii_case("auto") {
        return Ok(BatchSize::Auto);
    }
    parse_positive_integer(value, label).map(BatchSize::Fixed)
}

/// `selectAutoBatchSize`: among successful trials `(batch size, symbols per second)`, the smallest
/// batch within `tolerance` (3%) of the fastest.
pub fn select_auto_batch_size(trials: &[(usize, f64)], tolerance: f64) -> Option<usize> {
    let fastest = trials.iter().map(|t| t.1).fold(f64::NEG_INFINITY, f64::max);
    trials
        .iter()
        .filter(|t| t.1 >= fastest * (1.0 - tolerance))
        .map(|t| t.0)
        .min()
}

/// The vector-cache key for a model at a precision (`vectorCacheModel`): q8 keeps the plain name
/// so rows written before dtype selection stay valid.
pub fn vector_cache_model(model: &str, dtype: EmbedDtype) -> String {
    match dtype {
        EmbedDtype::Q8 => model.to_string(),
        other => format!("{model}#dtype={}", other.name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_dtype_precedence() {
        // flag > env > default; trimmed and lower-cased; empty falls through.
        assert_eq!(resolve_embed_device(None, None), Ok(EmbedDevice::Cpu));
        assert_eq!(
            resolve_embed_device(None, Some(" DML ")),
            Ok(EmbedDevice::Dml)
        );
        assert_eq!(
            resolve_embed_device(Some("cuda"), Some("dml")),
            Ok(EmbedDevice::Cuda)
        );
        assert_eq!(
            resolve_embed_device(Some("  "), Some("coreml")),
            Ok(EmbedDevice::Coreml)
        );
        assert_eq!(
            resolve_embed_device(Some("tpu"), None).unwrap_err(),
            "Unknown embedding device \"tpu\". Supported: auto, cpu, gpu, webgpu, cuda, dml, coreml"
        );
        assert_eq!(resolve_embed_dtype(None, None), Ok(EmbedDtype::Q8));
        assert_eq!(
            resolve_embed_dtype(Some("FP16"), Some("fp32")),
            Ok(EmbedDtype::Fp16)
        );
        assert_eq!(
            resolve_embed_dtype(None, Some("fp32")),
            Ok(EmbedDtype::Fp32)
        );
        assert_eq!(
            resolve_embed_dtype(Some("int4"), None).unwrap_err(),
            "Unknown embedding dtype \"int4\". Supported: q8, fp16, fp32"
        );
    }

    #[test]
    fn batch_parsing_and_auto_selection() {
        let label = "Embedding batch size";
        assert_eq!(parse_batch_size(" Auto ", label), Ok(BatchSize::Auto));
        assert_eq!(parse_batch_size("64", label), Ok(BatchSize::Fixed(64)));
        assert_eq!(parse_batch_size("4096", label), Ok(BatchSize::Fixed(4096)));
        for bad in ["0", "4097", "1.5", "x", "", "-1"] {
            assert_eq!(
                parse_batch_size(bad, label).unwrap_err(),
                "Embedding batch size must be an integer from 1 to 4096",
                "{bad:?}"
            );
        }
        // The smallest batch within 3% of the fastest wins.
        let trials = [(1, 100.0), (64, 400.0), (128, 410.0), (256, 300.0)];
        assert_eq!(select_auto_batch_size(&trials, 0.03), Some(64));
        assert_eq!(select_auto_batch_size(&[], 0.03), None);
    }

    #[test]
    fn dtype_files_and_cache_identity() {
        let arctic = embed_model(DEFAULT_EMBED_MODEL).unwrap();
        assert_eq!(
            EmbedDtype::Q8.model_file(arctic),
            "onnx/model_quantized.onnx"
        );
        assert_eq!(EmbedDtype::Fp16.model_file(arctic), "onnx/model_fp16.onnx");
        assert_eq!(EmbedDtype::Fp32.model_file(arctic), "onnx/model.onnx");
        // q8 keeps the plain key (older rows stay valid); other precisions are separate.
        assert_eq!(vector_cache_model("m", EmbedDtype::Q8), "m");
        assert_eq!(vector_cache_model("m", EmbedDtype::Fp16), "m#dtype=fp16");
        assert_eq!(vector_cache_model("m", EmbedDtype::Fp32), "m#dtype=fp32");
    }

    #[test]
    fn registry_table() {
        let names: Vec<&str> = EMBED_MODELS.iter().map(|m| m.name).collect();
        assert_eq!(
            names,
            [
                "Snowflake/snowflake-arctic-embed-xs",
                "BAAI/bge-small-en-v1.5",
                "nomic-ai/nomic-embed-text-v1.5",
                "jinaai/jina-embeddings-v2-base-code"
            ]
        );
        let arctic = embed_model(DEFAULT_EMBED_MODEL).unwrap();
        assert_eq!(
            (arctic.repo, arctic.dim, arctic.store_dim, arctic.pooling),
            (DEFAULT_EMBED_MODEL, 384, 384, Pooling::Cls)
        );
        assert_eq!(arctic.doc_prefix, "");
        assert_eq!(arctic.query_prefix, BGE_QUERY_PREFIX);
        let bge = embed_model("BAAI/bge-small-en-v1.5").unwrap();
        assert_eq!(bge.repo, "onnx-community/bge-small-en-v1.5-ONNX");
        assert_eq!(bge.query_prefix, BGE_QUERY_PREFIX);
        assert!(bge.files.contains(&"onnx/model_quantized.onnx_data"));
        let nomic = embed_model("nomic-ai/nomic-embed-text-v1.5").unwrap();
        assert_eq!(
            (nomic.dim, nomic.store_dim, nomic.pooling),
            (768, 256, Pooling::Mean)
        );
        assert_eq!(
            (nomic.doc_prefix, nomic.query_prefix),
            ("search_document: ", "search_query: ")
        );
        let jina = embed_model("jinaai/jina-embeddings-v2-base-code").unwrap();
        assert_eq!(
            (jina.dim, jina.store_dim, jina.pooling),
            (768, 768, Pooling::Mean)
        );
        assert_eq!((jina.doc_prefix, jina.query_prefix), ("", ""));
        for model in &EMBED_MODELS {
            assert_eq!(model.max_chars, 800);
            assert_eq!(model.quantized_model, "onnx/model_quantized.onnx");
            assert_eq!(model.full_model, "onnx/model.onnx");
            assert_eq!(
                &model.files[..3],
                ["config.json", "tokenizer.json", "tokenizer_config.json"]
            );
        }
        assert!(embed_model("fake").is_none());
        assert!(embed_model(" Snowflake/snowflake-arctic-embed-xs").is_none());
        assert_eq!((FAKE_MODEL, FAKE_DIM, FAKE_MAX_CHARS), ("fake", 16, 800));
    }

    const SUPPORTED: &str = "Supported: Snowflake/snowflake-arctic-embed-xs, BAAI/bge-small-en-v1.5, nomic-ai/nomic-embed-text-v1.5, jinaai/jina-embeddings-v2-base-code";

    #[test]
    fn resolution_precedence_and_unknown_model() {
        // embeddings.test.mjs "resolveEmbedModel precedence and unknown model".
        let name = |explicit, env| resolve_embed_model(explicit, env).map(|m| m.name);
        assert_eq!(name(None, None), Ok(DEFAULT_EMBED_MODEL));
        assert_eq!(
            name(None, Some("nomic-ai/nomic-embed-text-v1.5")),
            Ok("nomic-ai/nomic-embed-text-v1.5")
        );
        assert_eq!(
            name(
                Some("BAAI/bge-small-en-v1.5"),
                Some("nomic-ai/nomic-embed-text-v1.5")
            ),
            Ok("BAAI/bge-small-en-v1.5")
        );
        assert_eq!(
            name(Some("  "), Some(" BAAI/bge-small-en-v1.5\n")),
            Ok("BAAI/bge-small-en-v1.5")
        );
        assert_eq!(name(Some(""), Some("")), Ok(DEFAULT_EMBED_MODEL));
        assert_eq!(
            name(Some(" bogus/model "), None),
            Err(format!(
                "Unknown embedding model \"bogus/model\". {SUPPORTED}"
            ))
        );
        assert_eq!(
            name(None, Some("nope")),
            Err(format!("Unknown embedding model \"nope\". {SUPPORTED}"))
        );
        assert_eq!(
            unknown_model_message("fake"),
            format!("Unknown embedding model \"fake\". {SUPPORTED}")
        );
    }

    #[test]
    fn cache_directory_resolution() {
        let cwd = Path::new("/work/dir");
        assert_eq!(
            model_cache_dir(cwd, Some("models"), Some("/home/u"), None),
            PathBuf::from("/work/dir/models")
        );
        assert_eq!(
            model_cache_dir(cwd, Some("../m/./x"), None, None),
            PathBuf::from("/work/m/x")
        );
        assert_eq!(
            model_cache_dir(cwd, Some("/abs/cache"), None, None),
            PathBuf::from("/abs/cache")
        );
        assert_eq!(
            model_cache_dir(cwd, Some(""), Some("/home/u"), Some("/pw")),
            PathBuf::from("/home/u/.cache/ace/models")
        );
        assert_eq!(
            model_cache_dir(cwd, None, Some("rel-home"), None),
            PathBuf::from("/work/dir/rel-home/.cache/ace/models")
        );
        assert_eq!(
            model_cache_dir(cwd, None, Some(""), Some("/pw")),
            PathBuf::from("/pw/.cache/ace/models")
        );
        assert_eq!(
            model_cache_dir(cwd, None, None, None),
            PathBuf::from("/.cache/ace/models")
        );
    }

    #[test]
    fn embed_text_examples() {
        let text = build_embed_text(
            "function",
            "refreshTokenFlow",
            "function refreshTokenFlow()",
            None,
            "auth.ts",
            800,
        );
        assert_eq!(
            text,
            "function refreshTokenFlow function refreshTokenFlow()\n\nauth.ts"
        );
        assert_eq!(utf16_len(&text), 62);
        assert_eq!(
            build_embed_text(
                "function",
                "scanAll",
                "function scanAll()",
                Some("Scan the tuner for channels."),
                "lib/tuner.ts",
                800
            ),
            "function scanAll function scanAll()\nScan the tuner for channels.\nlib/tuner.ts"
        );
        assert_eq!(
            build_embed_text(
                "method",
                "Widget::resize",
                "void Widget::resize(int w)",
                None,
                "lib/shape.cpp",
                800
            ),
            "method Widget::resize void Widget::resize(int w)\n\nlib/shape.cpp"
        );
        let long = build_embed_text("constant", "LONG", &"x".repeat(900), None, "long.ts", 800);
        assert_eq!(utf16_len(&long), 800);
        assert!(long.starts_with("constant LONG xxx"));
        assert!(long.chars().skip(14).all(|c| c == 'x'));
        let astral = build_embed_text(
            "function",
            "astral",
            "const s = \"😀😀\"",
            None,
            "a.ts",
            800,
        );
        assert_eq!(utf16_len(&astral), 38);
    }

    #[test]
    fn truncation_counts_utf16_units() {
        assert_eq!(truncate_utf16("abc", 3), "abc");
        assert_eq!(truncate_utf16("abcd", 3), "abc");
        assert_eq!(truncate_utf16("", 0), "");
        assert_eq!(truncate_utf16("ab", 0), "");
        // A surrogate pair cut in half: the lone high surrogate becomes U+FFFD (UTF-8 EF BF BD).
        let cut = truncate_utf16("a 😀", 3);
        assert_eq!(cut, "a \u{FFFD}");
        assert_eq!(cut.as_bytes(), [0x61, 0x20, 0xEF, 0xBF, 0xBD]);
        assert_eq!(truncate_utf16("a 😀", 4), "a 😀");
        assert_eq!(truncate_utf16("a 😀b", 4), "a 😀");
        assert_eq!(truncate_utf16("é😀", 2), "é\u{FFFD}");
    }
}
