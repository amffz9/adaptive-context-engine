//! `ace embed`'s engine half: `embed_project`, the `.ace.json` `embedModel` key and the embedder
//! settings the front end builds from the environment.

use crate::errors::{cancelled, internal, store_error, usage};
use crate::indexer::{IndexHooks, Step, check_cancelled};
use crate::location::password_database_home;
use ace_core::embedding::{
    BatchSize, DEFAULT_EMBED_BATCH_SIZE, DEFAULT_WRITE_BATCH_SIZE, EmbedDevice, EmbedDtype,
    FAKE_MODEL, build_embed_text, model_cache_dir, parse_batch_size, parse_positive_integer,
    resolve_embed_device, resolve_embed_dtype, select_auto_batch_size, vector_cache_model,
};
use ace_core::envelope::{CliError, ErrorCode};
use ace_core::text::{js_trim, utf16_len};
use ace_embed::{EmbedError, Embedder};
use ace_store::vectors::{TextHash, VectorGroup, embed_text_hash};
use ace_store::{Store, StoreError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Groups per write transaction and per progress report.
pub const EMBED_STORE_BATCH: usize = 32;

/// Counts `embed` reports (`embedded + reused <= total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EmbedOutcome {
    pub embedded: u64,
    pub reused: u64,
    pub total: u64,
}

/// What the front end reads from the request environment for the loader. The
/// progress interval stays with `StderrHooks`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmbedSettings {
    /// `ACE_EMBEDDER` is exactly `fake`.
    pub fake: bool,
    /// `ACE_EMBED_MODEL`, raw.
    pub env_model: Option<String>,
    /// The model cache directory, already resolved.
    pub cache_dir: PathBuf,
    /// `ACE_MODEL_CACHE` was set (non-empty): the user's own choice, used alone.
    pub cache_explicit: bool,
    /// `ACE_THREADS` when set and a positive integer.
    pub threads: Option<usize>,
    /// `ACE_EMBED_DEVICE`, raw.
    pub env_device: Option<String>,
    /// `ACE_EMBED_DTYPE`, raw.
    pub env_dtype: Option<String>,
    /// `ACE_EMBED_BATCH_SIZE`, raw.
    pub env_batch_size: Option<String>,
    /// `ACE_EMBED_WRITE_BATCH_SIZE`, raw.
    pub env_write_batch_size: Option<String>,
    /// Where downloads come from and through which proxy.
    pub network: ace_embed::Network,
}

/// The proxy variables, first set wins.
const PROXY_VARS: [&str; 6] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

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
        let explicit = var("ACE_MODEL_CACHE");
        let cache_dir = model_cache_dir(
            cwd,
            explicit.as_deref(),
            home.as_deref(),
            password_home.as_deref(),
        );
        EmbedSettings {
            fake: var("ACE_EMBEDDER").as_deref() == Some(FAKE_MODEL),
            env_model: var("ACE_EMBED_MODEL"),
            cache_dir,
            cache_explicit: explicit.as_deref().is_some_and(|value| !value.is_empty()),
            threads: var("ACE_THREADS")
                .as_deref()
                .map(js_trim)
                .and_then(|text| text.parse::<usize>().ok())
                .filter(|count| *count > 0),
            env_device: var("ACE_EMBED_DEVICE"),
            env_dtype: var("ACE_EMBED_DTYPE"),
            env_batch_size: var("ACE_EMBED_BATCH_SIZE"),
            env_write_batch_size: var("ACE_EMBED_WRITE_BATCH_SIZE"),
            network: ace_embed::Network {
                endpoint: var("ACE_HF_ENDPOINT"),
                proxy: PROXY_VARS
                    .iter()
                    .find_map(|name| var(name).filter(|value| !value.trim().is_empty())),
                no_proxy: var("NO_PROXY").or_else(|| var("no_proxy")),
            },
        }
    }
}

/// `<root>/.ace/models` when `root` is in repo-local mode: models found there need no access
/// outside the repository.
pub fn repo_models_dir(root: &Path, env: &crate::location::Env) -> Option<PathBuf> {
    crate::location::index_location(root, root, env)
        .ok()
        .filter(|location| location.repo_local)
        .map(|location| {
            location
                .root
                .join(crate::location::REPO_LOCAL_DIR_NAME)
                .join("models")
        })
}

/// What to do about a refused model read: where models can come from without that access.
pub fn model_block_advice(root: &Path, repo_local: bool, cache_dir: &Path) -> String {
    if repo_local {
        format!(
            "Run `ace embed` once outside the sandbox, or allow network access: the model is then              linked or downloaded into {}",
            root.join(crate::location::REPO_LOCAL_DIR_NAME)
                .join("models")
                .display()
        )
    } else {
        format!(
            "Allow reading {}, or set \"indexDir\": \".\" in .ace.json so the model can live in              the repository",
            cache_dir.display()
        )
    }
}

/// Reports each refused model read through `hooks` ([`crate::blocked::report`]); `did` says
/// what the command did instead.
pub fn report_model_blocks(
    hooks: &mut dyn IndexHooks,
    root: &Path,
    repo_local: bool,
    refused: Vec<ace_embed::resolve::Blocked>,
    did: &str,
    cache_dir: &Path,
) {
    for blocked in refused {
        crate::blocked::report(
            hooks,
            root,
            repo_local,
            &blocked,
            did,
            &model_block_advice(root, repo_local, cache_dir),
        );
    }
}

/// `embed_unavailable` (exit 5) with the loader's message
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
        EmbedError::Cancelled => cancelled(),
    }
}

/// A value under `key` of `<root>/.ace.json`: `None` when the file is missing, unreadable or not
/// JSON, or the key is absent or `null`.
fn load_embed_config_value(root: &Path, key: &str) -> Option<serde_json::Value> {
    let bytes = std::fs::read(root.join(".ace.json")).ok()?;
    let parsed =
        serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(&bytes)).ok()?;
    match parsed.get(key) {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(value.clone()),
    }
}

/// The trimmed string under `key`, a usage error when the value is not a string or trims to empty.
pub fn load_embed_string_config(root: &Path, key: &str) -> Result<Option<String>, CliError> {
    match load_embed_config_value(root, key) {
        None => Ok(None),
        Some(serde_json::Value::String(value)) if !js_trim(&value).is_empty() => {
            Ok(Some(js_trim(&value).to_string()))
        }
        Some(_) => Err(CliError::new(
            ErrorCode::Usage,
            format!(".ace.json: {key} must be a non-empty string"),
        )),
    }
}

/// Device, precision and batch sizes for one command (flag > `.ace.json` > environment >
/// default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbedChoices {
    pub device: EmbedDevice,
    pub dtype: EmbedDtype,
    /// `None` keeps the default of one text per model call.
    pub batch: Option<BatchSize>,
    pub write_batch: usize,
}

/// The textual form of a `.ace.json` value for `Number(String(value))` parsing.
fn config_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The inference device: `--device`, else `embedDevice` in `.ace.json`, else `ACE_EMBED_DEVICE`.
pub fn resolve_device(
    root: &Path,
    flag: Option<&str>,
    settings: &EmbedSettings,
) -> Result<EmbedDevice, CliError> {
    let configured = load_embed_string_config(root, "embedDevice")?;
    let requested = flag.map(str::to_string).or(configured);
    resolve_embed_device(requested.as_deref(), settings.env_device.as_deref()).map_err(usage)
}

/// The model precision: `--dtype`, else `embedDtype` in `.ace.json`, else `ACE_EMBED_DTYPE`.
pub fn resolve_dtype(
    root: &Path,
    flag: Option<&str>,
    settings: &EmbedSettings,
) -> Result<EmbedDtype, CliError> {
    let configured = load_embed_string_config(root, "embedDtype")?;
    let requested = flag.map(str::to_string).or(configured);
    resolve_embed_dtype(requested.as_deref(), settings.env_dtype.as_deref()).map_err(usage)
}

/// The device, dtype, batch size and write batch size together.
pub fn resolve_choices(
    root: &Path,
    device: Option<&str>,
    dtype: Option<&str>,
    batch: Option<&str>,
    write_batch: Option<&str>,
    settings: &EmbedSettings,
) -> Result<EmbedChoices, CliError> {
    let device = resolve_device(root, device, settings)?;
    let dtype = resolve_dtype(root, dtype, settings)?;
    let raw_batch = batch
        .map(str::to_string)
        .or_else(|| load_embed_config_value(root, "embedBatchSize").map(|v| config_text(&v)))
        .or_else(|| settings.env_batch_size.clone());
    let batch = raw_batch
        .map(|raw| parse_batch_size(&raw, "Embedding batch size"))
        .transpose()
        .map_err(usage)?;
    let raw_write = write_batch
        .map(str::to_string)
        .or_else(|| load_embed_config_value(root, "embedWriteBatchSize").map(|v| config_text(&v)))
        .or_else(|| settings.env_write_batch_size.clone());
    let write_batch = match raw_write {
        Some(raw) => parse_positive_integer(&raw, "Embedding write batch size").map_err(usage)?,
        None => DEFAULT_WRITE_BATCH_SIZE,
    };
    Ok(EmbedChoices {
        device,
        dtype,
        batch,
        write_batch,
    })
}

/// The trimmed `embedModel` of `<root>/.ace.json`; `None` when the file is missing, unreadable or
/// not JSON, or the key is absent or `null`; a usage error when the value is not a string or trims
/// to empty.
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

/// Runs one store write under the root's writer lock: the lock is taken for this transaction
/// only, never across a model call.
fn locked<T>(
    store: &mut Store,
    hooks: &mut dyn IndexHooks,
    write: impl FnOnce(&mut Store) -> Result<T, StoreError>,
) -> Result<T, CliError> {
    let _lock = crate::indexer::lock_writer(store, hooks)?;
    write(store).map_err(store_error)
}

/// One model call of `embed`: stops before it when the work is cancelled, ticks after it, and
/// reports a terminated call as cancelled.
fn model_call(
    embedder: &mut dyn Embedder,
    texts: &[String],
    hooks: &mut dyn IndexHooks,
    step: Step,
) -> Result<Result<Vec<Vec<f32>>, EmbedError>, CliError> {
    check_cancelled(hooks)?;
    let result = embedder.embed_documents(texts);
    if matches!(result, Err(EmbedError::Cancelled)) || hooks.cancelled() {
        return Err(cancelled());
    }
    hooks.tick(step);
    Ok(result)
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

/// How `embed_project_with` batches its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbedOptions {
    /// Texts per model call (`--batch-size`).
    pub batch: BatchSize,
    /// Groups per write transaction and per progress report (`--write-batch-size`).
    pub write_batch: usize,
    /// Embed uncached texts shortest first, so a padded batch wastes less.
    pub sort_by_length: bool,
}

impl EmbedOptions {
    /// 32 groups per model call and per transaction, first-seen order (what [`embed_project`]
    /// uses).
    pub const LEGACY: EmbedOptions = EmbedOptions {
        batch: BatchSize::Fixed(EMBED_STORE_BATCH),
        write_batch: EMBED_STORE_BATCH,
        sort_by_length: false,
    };
}

impl Default for EmbedOptions {
    fn default() -> Self {
        EmbedOptions {
            batch: BatchSize::Fixed(DEFAULT_EMBED_BATCH_SIZE),
            write_batch: DEFAULT_WRITE_BATCH_SIZE,
            sort_by_length: true,
        }
    }
}

/// One timed batch-size trial of `--batch-size auto`.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchTrial {
    pub batch_size: usize,
    pub elapsed_ms: f64,
    pub symbols_per_second: f64,
    pub error: Option<String>,
}

/// Where the time of one `embed` went (milliseconds; `EmbedProjectTimings`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EmbedTimings {
    pub prepare_ms: f64,
    pub cache_ms: f64,
    pub tune_ms: f64,
    pub inference_ms: f64,
    pub post_process_ms: f64,
    pub write_ms: f64,
}

/// [`EmbedOutcome`] plus what the run chose and measured.
#[derive(Debug, Clone, PartialEq)]
pub struct EmbedReport {
    pub outcome: EmbedOutcome,
    /// The batch size used at the end (after `auto` or an out-of-memory retry).
    pub batch_size: usize,
    pub write_batch_size: usize,
    pub trials: Vec<BatchTrial>,
    pub timings: EmbedTimings,
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// Whether a runtime's message reports an out-of-memory failure.
fn is_oom(message: &str) -> bool {
    let lower = message.to_lowercase();
    [
        "out of memory",
        "allocation",
        "resource exhausted",
        "e_outofmemory",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Embeds with the 32-group batching of [`EmbedOptions::LEGACY`].
pub fn embed_project(
    store: &mut Store,
    embedder: &mut dyn Embedder,
    force: bool,
    hooks: &mut dyn IndexHooks,
) -> Result<EmbedOutcome, CliError> {
    embed_project_with(store, embedder, force, &EmbedOptions::LEGACY, hooks).map(|r| r.outcome)
}

/// Embeds with batch size, write batch and length sorting: phase 1 links cached texts; phase 2
/// embeds the rest in length order, `batch` texts per model call (an out-of-memory error halves the
/// batch and retries), and writes every `write_batch` groups.
///
/// The work's token (`hooks.token()`) is checked before every model call and the embedder is
/// bound to it, so a cancel ends the call in progress; the run then fails as cancelled with every
/// committed batch kept (vectors inferred since the last commit are dropped). Progress is
/// reported per committed batch and, between two, per model call.
pub fn embed_project_with(
    store: &mut Store,
    embedder: &mut dyn Embedder,
    force: bool,
    options: &EmbedOptions,
    hooks: &mut dyn IndexHooks,
) -> Result<EmbedReport, CliError> {
    embedder.bind(hooks.token());
    let result = embed_bound(store, embedder, force, options, hooks);
    embedder.bind(None);
    result
}

#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
fn embed_bound(
    store: &mut Store,
    embedder: &mut dyn Embedder,
    force: bool,
    options: &EmbedOptions,
    hooks: &mut dyn IndexHooks,
) -> Result<EmbedReport, CliError> {
    let prepare_start = Instant::now();
    let mut timings = EmbedTimings::default();
    let mut trials: Vec<BatchTrial> = Vec::new();
    let model = embedder.model().to_string();
    let dtype = embedder.dtype();
    let cache_model = vector_cache_model(&model, dtype);
    let dim = width(embedder.dimension(), "dimension")?;
    let max_chars = embedder.max_chars();
    let max_chars_u32 = width(max_chars, "max_chars")?;
    let write_batch = options.write_batch.max(1);
    let requested = match options.batch {
        BatchSize::Fixed(size) => size.max(1),
        BatchSize::Auto => DEFAULT_EMBED_BATCH_SIZE,
    };

    locked(store, hooks, |store| {
        store.ensure_embed_model_dtype(&model, dtype.name(), dim, max_chars_u32)
    })?;
    if force {
        locked(store, hooks, |store| store.clear_vectors(&cache_model))?;
    }

    let pending = store.pending_embed_symbols().map_err(store_error)?;
    let total = pending.len();
    if total == 0 {
        hooks.embed_progress(0, 0);
        timings.prepare_ms = ms(prepare_start);
        return Ok(EmbedReport {
            outcome: EmbedOutcome::default(),
            batch_size: requested,
            write_batch_size: write_batch,
            trials,
            timings,
        });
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
    timings.prepare_ms = ms(prepare_start);

    // Phase 1: texts already cached for this model, precision and width are only linked.
    let cache_start = Instant::now();
    let keys: Vec<(TextHash, Vec<i64>)> = groups
        .iter()
        .map(|group| (group.hash, group.symbol_ids.clone()))
        .collect();
    let (linked, mut uncached) = locked(store, hooks, |store| {
        store.link_cached(&cache_model, dim, &keys)
    })?;
    timings.cache_ms = ms(cache_start);
    let mut outcome = EmbedOutcome {
        embedded: 0,
        reused: linked,
        total: total as u64,
    };
    let mut done = linked as usize;
    hooks.embed_progress(done, total);

    if options.sort_by_length {
        // Similar lengths share a batch with little padding; ties by hash for a stable order.
        uncached.sort_by(|&a, &b| {
            utf16_len(&groups[a].text)
                .cmp(&utf16_len(&groups[b].text))
                .then_with(|| groups[a].hash.cmp(&groups[b].hash))
        });
    }

    let metrics_before = embedder.metrics();
    let mut batch = requested;
    if options.batch == BatchSize::Auto && !uncached.is_empty() {
        let tune_start = Instant::now();
        let sample_len = uncached.len().min(1024);
        let sample: Vec<String> = (0..sample_len)
            .map(|i| {
                groups[uncached[i * uncached.len() / sample_len]]
                    .text
                    .clone()
            })
            .collect();
        let warmup_len = sample.len().min(8);
        let warmup: Vec<String> = (0..warmup_len)
            .map(|i| sample[i * sample.len() / warmup_len].clone())
            .collect();
        model_call(embedder, &warmup, hooks, Step::TuningBatchSize)?
            .map_err(|error| internal(error.message()))?;
        let mut candidates: Vec<usize> = [1usize, 64, 128, 256]
            .into_iter()
            .filter(|size| *size <= sample.len())
            .collect();
        if candidates.is_empty() {
            candidates.push(sample.len());
        }
        for candidate in candidates {
            let started = Instant::now();
            let mut run: Result<(), EmbedError> = Ok(());
            for chunk in sample.chunks(candidate) {
                if let Err(error) = model_call(embedder, chunk, hooks, Step::TuningBatchSize)? {
                    run = Err(error);
                    break;
                }
            }
            match run {
                Ok(()) => {
                    let elapsed = ms(started).max(0.01);
                    trials.push(BatchTrial {
                        batch_size: candidate,
                        elapsed_ms: elapsed,
                        symbols_per_second: sample.len() as f64 * 1000.0 / elapsed,
                        error: None,
                    });
                }
                Err(error) => {
                    let message = error.message();
                    trials.push(BatchTrial {
                        batch_size: candidate,
                        elapsed_ms: ms(started),
                        symbols_per_second: 0.0,
                        error: Some(message.clone()),
                    });
                    if is_oom(&message) {
                        break;
                    }
                    return Err(internal(message));
                }
            }
        }
        let good: Vec<(usize, f64)> = trials
            .iter()
            .filter(|trial| trial.error.is_none())
            .map(|trial| (trial.batch_size, trial.symbols_per_second))
            .collect();
        if let Some(best) = select_auto_batch_size(&good, 0.03) {
            batch = best;
        }
        timings.tune_ms = ms(tune_start);
    }

    // Phase 2: infer batch by batch, write every `write_batch` groups.
    let mut staged: Vec<(usize, Vec<f32>)> = Vec::new();
    let flush = |staged: &mut Vec<(usize, Vec<f32>)>,
                 store: &mut Store,
                 hooks: &mut dyn IndexHooks,
                 done: &mut usize,
                 outcome: &mut EmbedOutcome,
                 timings: &mut EmbedTimings|
     -> Result<(), CliError> {
        if staged.is_empty() {
            return Ok(());
        }
        let write_start = Instant::now();
        let group_batch: Vec<VectorGroup<'_>> = staged
            .iter()
            .map(|(i, vector)| VectorGroup {
                hash: groups[*i].hash,
                vector,
                symbol_ids: &groups[*i].symbol_ids,
            })
            .collect();
        let written = locked(store, hooks, |store| {
            store.write_vector_batch(&cache_model, dim, max_chars_u32, &group_batch)
        })?;
        outcome.embedded += written.embedded;
        outcome.reused += written.reused;
        *done += staged
            .iter()
            .map(|(i, _)| groups[*i].symbol_ids.len())
            .sum::<usize>();
        timings.write_ms += ms(write_start);
        staged.clear();
        hooks.embed_progress(*done, total);
        Ok(())
    };
    let mut start = 0;
    while start < uncached.len() {
        let end = (start + batch).min(uncached.len());
        let slice = &uncached[start..end];
        let texts: Vec<String> = slice.iter().map(|&i| groups[i].text.clone()).collect();
        let vectors = match model_call(embedder, &texts, hooks, Step::Embedding)? {
            Ok(vectors) => vectors,
            Err(error) => {
                let message = error.message();
                if batch > 1 && is_oom(&message) {
                    batch = (batch / 2).max(1);
                    continue;
                }
                return Err(internal(message));
            }
        };
        if vectors.len() != texts.len() {
            return Err(internal(format!(
                "Embedder returned {} vectors for {} texts",
                vectors.len(),
                texts.len()
            )));
        }
        staged.extend(slice.iter().copied().zip(vectors));
        start = end;
        if staged.len() >= write_batch {
            flush(
                &mut staged,
                store,
                hooks,
                &mut done,
                &mut outcome,
                &mut timings,
            )?;
        } else if start < uncached.len() {
            // Between two committed batches (the last one follows at once): the symbols whose
            // vectors are ready.
            let inferred: usize = staged
                .iter()
                .map(|(i, _)| groups[*i].symbol_ids.len())
                .sum();
            hooks.embed_progress(done + inferred, total);
        }
    }
    flush(
        &mut staged,
        store,
        hooks,
        &mut done,
        &mut outcome,
        &mut timings,
    )?;

    let metrics_after = embedder.metrics();
    timings.inference_ms = metrics_after.inference_ms - metrics_before.inference_ms;
    timings.post_process_ms = metrics_after.post_process_ms - metrics_before.post_process_ms;
    Ok(EmbedReport {
        outcome,
        batch_size: batch,
        write_batch_size: write_batch,
        trials,
        timings,
    })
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
