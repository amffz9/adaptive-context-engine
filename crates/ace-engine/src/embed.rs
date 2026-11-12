//! `ace embed`'s engine half: `embed_project`, the `.ace.json` `embedModel` key and the embedder
//! settings the front end builds from the environment. Contract:
//! `plans/rust-port/contracts/embeddings.md` sections 6, 7.3 and 9.2; oracle `src/engine.ts`
//! (`loadEmbedModelConfig`, `embedUnavailableError`, `cmdEmbed`) and `src/index-store.ts`
//! (`embedProject`).

use crate::indexer::IndexHooks;
use crate::location::password_database_home;
use ace_core::embedding::{FAKE_MODEL, build_embed_text, model_cache_dir};
use ace_core::envelope::{CliError, ErrorCode};
use ace_core::text::js_trim;
use ace_embed::{EmbedError, Embedder};
use ace_store::vectors::{TextHash, VectorGroup, embed_text_hash};
use ace_store::{Store, StoreError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Groups per write transaction and per progress report.
pub const EMBED_STORE_BATCH: usize = 32;

/// Counts `embed` reports (`embedded + reused <= total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EmbedOutcome {
    pub embedded: u64,
    pub reused: u64,
    pub total: u64,
}

/// What the front end reads from the request environment for the loader (section 9.2). The
/// progress interval stays with `StderrHooks`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmbedSettings {
    /// `ACE_EMBEDDER` is exactly `fake`.
    pub fake: bool,
    /// `ACE_EMBED_MODEL`, raw.
    pub env_model: Option<String>,
    /// `model_cache_dir` (section 2.3), already resolved.
    pub cache_dir: PathBuf,
    /// `ACE_THREADS` when set and a positive integer.
    pub threads: Option<usize>,
}

impl EmbedSettings {
    /// Reads the settings through `var` (the process environment in production): `ACE_EMBEDDER`
    /// exactly `fake`, `ACE_EMBED_MODEL` raw, the model cache directory (`ACE_MODEL_CACHE`, else
    /// `<HOME>/.cache/ace/models`, both resolved against `cwd`, else the password-database home)
    /// and `ACE_THREADS` when it is a positive integer.
    pub fn from_vars(cwd: &Path, var: impl Fn(&str) -> Option<String>) -> Self {
        let home = var("HOME");
        let password_home = if home.as_deref().is_none_or(str::is_empty) {
            password_database_home()
        } else {
            None
        };
        let cache_dir = model_cache_dir(
            cwd,
            var("ACE_MODEL_CACHE").as_deref(),
            home.as_deref(),
            password_home.as_deref(),
        );
        EmbedSettings {
            fake: var("ACE_EMBEDDER").as_deref() == Some(FAKE_MODEL),
            env_model: var("ACE_EMBED_MODEL"),
            cache_dir,
            threads: var("ACE_THREADS")
                .as_deref()
                .map(js_trim)
                .and_then(|text| text.parse::<usize>().ok())
                .filter(|count| *count > 0),
        }
    }

    /// [`EmbedSettings::from_vars`] over the process environment.
    pub fn from_process(cwd: &Path) -> Self {
        EmbedSettings::from_vars(cwd, |name| std::env::var(name).ok())
    }
}

fn internal(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Internal, message)
}

fn store_error(error: StoreError) -> CliError {
    internal(error.to_string())
}

/// `embedUnavailableError` (section 7.3): `embed_unavailable` (exit 5) with the loader's message
/// and the cache-directory hint.
pub fn embed_unavailable_error(error: &EmbedError, cache_dir: &Path) -> CliError {
    CliError::new(
        ErrorCode::EmbedUnavailable,
        format!(
            "{}\nHint: the model is downloaded from huggingface.co on first use and cached in {} \
             (override with ACE_MODEL_CACHE). Check network access, or copy a populated cache \
             directory to an offline machine.",
            error.message(),
            cache_dir.display()
        ),
    )
}

/// An [`EmbedError`] as a command error: `Unavailable` is `embed_unavailable`, the rest internal.
pub fn embed_error(error: &EmbedError, cache_dir: &Path) -> CliError {
    match error {
        EmbedError::Unavailable { .. } => embed_unavailable_error(error, cache_dir),
        EmbedError::UnknownModel(_) | EmbedError::Runtime(_) => internal(error.message()),
    }
}

/// `loadEmbedModelConfig` (section 6.2 step 3): the trimmed `embedModel` of `<root>/.ace.json`;
/// `None` when the file is missing, unreadable or not JSON, or the key is absent or `null`; a
/// usage error when the value is not a string or trims to empty.
pub fn load_embed_model_config(root: &Path) -> Result<Option<String>, CliError> {
    let Ok(bytes) = std::fs::read(root.join(".ace.json")) else {
        return Ok(None);
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(None);
    };
    match parsed.get("embedModel") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) if !js_trim(value).is_empty() => {
            Ok(Some(js_trim(value).to_string()))
        }
        Some(_) => Err(CliError::new(
            ErrorCode::Usage,
            ".ace.json: embedModel must be a non-empty string",
        )),
    }
}

/// Runs one store write under the root's writer lock (section 6.5, deviation 5): the lock is
/// taken for this transaction only, never across a model call.
fn locked<T>(
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    write: impl FnOnce(&mut Store) -> Result<T, StoreError>,
) -> Result<T, CliError> {
    let _lock = store
        .lock_writer(&mut || hooks.writer_wait())
        .map_err(store_error)?;
    write(store).map_err(store_error)
}

fn width(value: usize, what: &str) -> Result<u32, CliError> {
    u32::try_from(value).map_err(|_| internal(format!("embedder {what} {value} is too large")))
}

/// One embed text and the pending symbols that share it.
struct Group {
    hash: TextHash,
    text: String,
    symbol_ids: Vec<i64>,
}

/// `embedProject` (section 6.4).
pub fn embed_project(
    store: &mut Store,
    embedder: &mut dyn Embedder,
    force: bool,
    hooks: &mut dyn IndexHooks,
) -> Result<EmbedOutcome, CliError> {
    let model = embedder.model().to_string();
    let dim = width(embedder.dimension(), "dimension")?;
    let max_chars = embedder.max_chars();
    let max_chars_u32 = width(max_chars, "max_chars")?;

    locked(store, hooks, |store| {
        store.ensure_embed_model(&model, dim, max_chars_u32)
    })?;
    if force {
        locked(store, hooks, |store| store.clear_vectors(&model))?;
    }

    let pending = store.pending_embed_symbols().map_err(store_error)?;
    let total = pending.len();
    if total == 0 {
        hooks.embed_progress(0, 0);
        return Ok(EmbedOutcome::default());
    }

    // Identical texts are embedded once: groups in first-seen order, ids in id order.
    let mut groups: Vec<Group> = Vec::new();
    let mut by_hash: HashMap<TextHash, usize> = HashMap::new();
    for symbol in pending {
        let text = build_embed_text(
            &symbol.kind,
            &symbol.name,
            &symbol.signature,
            symbol.doc_comment.as_deref(),
            &symbol.relative_path,
            max_chars,
        );
        let hash = embed_text_hash(&text);
        match by_hash.get(&hash) {
            Some(&index) => groups[index].symbol_ids.push(symbol.id),
            None => {
                by_hash.insert(hash, groups.len());
                groups.push(Group {
                    hash,
                    text,
                    symbol_ids: vec![symbol.id],
                });
            }
        }
    }

    // Phase 1: texts already cached for this model and width are only linked.
    let keys: Vec<(TextHash, Vec<i64>)> = groups
        .iter()
        .map(|group| (group.hash, group.symbol_ids.clone()))
        .collect();
    let (linked, uncached) = locked(store, hooks, |store| store.link_cached(&model, dim, &keys))?;
    let mut outcome = EmbedOutcome {
        embedded: 0,
        reused: linked,
        total: total as u64,
    };
    let mut done = linked as usize;
    hooks.embed_progress(done, total);

    // Phase 2: the rest, one model call and one transaction per slice.
    for slice in uncached.chunks(EMBED_STORE_BATCH) {
        let texts: Vec<String> = slice.iter().map(|&i| groups[i].text.clone()).collect();
        let vectors = embedder
            .embed_documents(&texts)
            .map_err(|error| internal(error.message()))?;
        if vectors.len() != texts.len() {
            return Err(internal(format!(
                "Embedder returned {} vectors for {} texts",
                vectors.len(),
                texts.len()
            )));
        }
        let batch: Vec<VectorGroup<'_>> = slice
            .iter()
            .zip(&vectors)
            .map(|(&i, vector)| VectorGroup {
                hash: groups[i].hash,
                vector,
                symbol_ids: &groups[i].symbol_ids,
            })
            .collect();
        let written = locked(store, hooks, |store| {
            store.write_vector_batch(&model, dim, max_chars_u32, &batch)
        })?;
        outcome.embedded += written.embedded;
        outcome.reused += written.reused;
        done += slice
            .iter()
            .map(|&i| groups[i].symbol_ids.len())
            .sum::<usize>();
        hooks.embed_progress(done, total);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_with(config: Option<&[u8]>) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ace-embed-config-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(bytes) = config {
            std::fs::write(dir.join(".ace.json"), bytes).unwrap();
        }
        dir
    }

    #[test]
    fn embed_model_config_follows_the_oracle() {
        let read = |config: Option<&[u8]>| {
            let root = root_with(config);
            let result = load_embed_model_config(&root).map_err(|e| (e.code, e.message));
            std::fs::remove_dir_all(&root).unwrap();
            result
        };
        let bad = Err((
            ErrorCode::Usage,
            ".ace.json: embedModel must be a non-empty string".to_string(),
        ));
        assert_eq!(read(None), Ok(None));
        assert_eq!(read(Some(b"{not json")), Ok(None));
        assert_eq!(read(Some(b"[1]")), Ok(None));
        assert_eq!(read(Some(b"\"text\"")), Ok(None));
        assert_eq!(read(Some(b"null")), Ok(None));
        assert_eq!(read(Some(b"{}")), Ok(None));
        assert_eq!(read(Some(br#"{"embedModel": null}"#)), Ok(None));
        assert_eq!(
            read(Some(br#"{"embedModel": "  BAAI/bge-small-en-v1.5 "}"#)),
            Ok(Some("BAAI/bge-small-en-v1.5".to_string()))
        );
        assert_eq!(read(Some(br#"{"embedModel": ""}"#)), bad);
        assert_eq!(read(Some(br#"{"embedModel": " \t"}"#)), bad);
        assert_eq!(read(Some(br#"{"embedModel": 3}"#)), bad);
        assert_eq!(read(Some(br#"{"embedModel": false}"#)), bad);
    }

    #[test]
    fn settings_come_from_the_variables() {
        let settings = EmbedSettings::from_vars(Path::new("/work"), |name| match name {
            "ACE_EMBEDDER" => Some("fake".into()),
            "ACE_MODEL_CACHE" => Some("m".into()),
            "ACE_THREADS" => Some("4".into()),
            _ => None,
        });
        assert!(settings.fake);
        assert_eq!(settings.cache_dir, PathBuf::from("/work/m"));
        assert_eq!(settings.threads, Some(4));
        assert_eq!(settings.env_model, None);
    }

    #[test]
    fn unavailable_errors_carry_the_cache_hint() {
        let error = EmbedError::Unavailable {
            model: "Snowflake/snowflake-arctic-embed-xs".into(),
            allow_download: false,
            detail: "model file not found: /c/x".into(),
        };
        let cli = embed_error(&error, Path::new("/tmp/m3/empty-models"));
        assert_eq!(cli.code, ErrorCode::EmbedUnavailable);
        assert_eq!(
            cli.message,
            "embed_model_unavailable: Snowflake/snowflake-arctic-embed-xs could not be loaded (run with downloads enabled to fetch it): model file not found: /c/x\nHint: the model is downloaded from huggingface.co on first use and cached in /tmp/m3/empty-models (override with ACE_MODEL_CACHE). Check network access, or copy a populated cache directory to an offline machine."
        );
        let internal = embed_error(&EmbedError::Runtime("boom".into()), Path::new("/c"));
        assert_eq!(
            (internal.code, internal.message.as_str()),
            (ErrorCode::Internal, "boom")
        );
    }
}
