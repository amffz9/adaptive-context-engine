//! `ace embed` and `ace benchmark`.

use super::shared::envelope;
use super::{Context, RunEnv};
use crate::embed::{self};
use crate::errors::{store_error, usage};
use crate::indexer::IndexHooks;
use ace_core::embedding::{BatchSize, DEFAULT_EMBED_BATCH_SIZE, resolve_embed_model};
use ace_core::envelope::{CliError, Envelope, ErrorCode};
use ace_core::request::{BenchmarkRequest, EmbedRequest};
use ace_core::text::js_trim;
use ace_embed::{EmbedError, Embedder, EmbedderLoader, LoadRequest};
use ace_store::Store;
use serde_json::{Map, Value, json};

const EMBED_USAGE: &str = "Usage: ace embed [--model name] [--device name] [--dtype name] [--batch-size N|auto] [--write-batch-size N] [--force] [--profile] [--json] [--quiet]";

const BENCHMARK_USAGE: &str = "Usage: ace benchmark [--model name] [--device name]... [--dtype name]... [--batch-size N]... [--sample-size N] [--json] [--quiet]";

/// Loads `model` for `ace embed` (downloads allowed): one stderr line per downloaded file, and
/// refused model reads reported through `hooks`.
fn load_embedder(
    root: &std::path::Path,
    model: &str,
    device: ace_core::embedding::EmbedDevice,
    dtype: ace_core::embedding::EmbedDtype,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Box<dyn Embedder>, CliError> {
    // One stderr line per downloaded file, through the command's hooks.
    let repo_models = embed::repo_models_dir(root, &env.env);
    let refused = std::cell::RefCell::new(Vec::new());
    let note_refused =
        |blocked: &ace_embed::resolve::Blocked| refused.borrow_mut().push(blocked.clone());
    let hooks_cell = std::cell::RefCell::new(&mut *hooks);
    let announce = |line: &str| hooks_cell.borrow_mut().notice(line);
    let loaded = loader.load(&LoadRequest {
        model,
        fake: env.embed.fake,
        allow_download: true,
        cache_dir: &env.embed.cache_dir,
        explicit_cache: env.embed.cache_explicit,
        repo_models: repo_models.as_deref(),
        on_blocked: Some(&note_refused),
        network: Some(&env.embed.network),
        threads: env.embed.threads,
        device,
        dtype,
        on_download: Some(&announce),
    });
    embed::report_model_blocks(
        hooks,
        root,
        repo_models.is_some(),
        refused.into_inner(),
        if loaded.is_ok() {
            "Loaded the model from elsewhere"
        } else {
            "The model could not be loaded"
        },
        &env.embed.cache_dir,
    );
    loaded.map_err(|error| embed::embed_error(&error, &env.embed.cache_dir))
}

/// `ace embed`: the index is already up to date; validates, loads the
/// embedder (downloads allowed) and embeds every pending symbol.
pub(super) fn cmd_embed(
    context: &mut Context,
    request: &EmbedRequest,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    if !request.positionals.is_empty() {
        return Err(usage(EMBED_USAGE));
    }
    // `--model` (even empty) > `.ace.json` `embedModel` > `ACE_EMBED_MODEL` > default. The
    // config is read (and validated) under the fake too, which then ignores every name.
    let requested = match &request.model {
        Some(model) => Some(model.clone()),
        None => embed::load_embed_model_config(&context.root)?,
    };
    // Device, precision and batch sizes: flag > `.ace.json` > `ACE_EMBED_*` > default.
    let choices = embed::resolve_choices(
        &context.root,
        request.device.as_deref(),
        request.dtype.as_deref(),
        request.batch_size.as_deref(),
        request.write_batch_size.as_deref(),
        &env.embed,
    )?;
    let model = if env.embed.fake {
        ace_core::embedding::FAKE_MODEL
    } else {
        resolve_embed_model(requested.as_deref(), env.embed.env_model.as_deref())
            .map_err(usage)?
            .name
    };

    let start = std::time::Instant::now();
    if !env.embed.fake {
        // Loading takes from a fraction of a second to many (a download, a GPU provider).
        hooks.notice(&format!("[ace] loading model {model}\u{2026}"));
    }
    let mut embedder = load_embedder(
        &context.root,
        model,
        choices.device,
        choices.dtype,
        env,
        loader,
        hooks,
    )?;
    let model_load_ms = start.elapsed().as_millis() as u64;
    let options = embed::EmbedOptions {
        batch: choices
            .batch
            .unwrap_or(BatchSize::Fixed(DEFAULT_EMBED_BATCH_SIZE)),
        write_batch: choices.write_batch,
        sort_by_length: true,
    };
    let report = embed::embed_project_with(
        &mut context.store,
        embedder.as_mut(),
        request.force,
        &options,
        hooks,
    )?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let symbols = context.store.embedding_status().map_err(store_error)?.total;
    let trials: Vec<Value> = report
        .trials
        .iter()
        .map(|trial| {
            let mut object = Map::new();
            object.insert("batchSize".into(), json!(trial.batch_size));
            object.insert("elapsedMs".into(), json!(trial.elapsed_ms));
            object.insert("symbolsPerSecond".into(), json!(trial.symbols_per_second));
            if let Some(error) = &trial.error {
                object.insert("error".into(), json!(error));
            }
            Value::Object(object)
        })
        .collect();
    let t = report.timings;
    Ok(envelope(
        context,
        "embed",
        json!({
            "model": embedder.model(),
            "device": choices.device.name(),
            "dtype": embedder.dtype().name(),
            "dim": embedder.dimension(),
            "embedded": report.outcome.embedded,
            "reused": report.outcome.reused,
            "total": report.outcome.total,
            "batchSize": report.batch_size,
            "writeBatchSize": report.write_batch_size,
            "batchTrials": trials,
            "profile": request.profile,
            "timings": {
                "modelLoadMs": model_load_ms,
                "prepareMs": t.prepare_ms,
                "cacheMs": t.cache_ms,
                "tuneMs": t.tune_ms,
                "inferenceMs": t.inference_ms,
                "postProcessMs": t.post_process_ms,
                "writeMs": t.write_ms,
            },
            "elapsedMs": elapsed_ms,
        }),
        Vec::new(),
        json!({"indexedSymbols": symbols}),
    ))
}

/// Splits `--device` / `--dtype` / `--batch-size` values on commas and whitespace.
fn flag_list(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| {
            value
                .split(|c: char| c == ',' || c.is_whitespace())
                .map(js_trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn dedupe<T: PartialEq + Copy>(items: Vec<T>) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Evenly spaced symbol texts, shortest first.
fn embedding_sample(
    store: &Store,
    limit: usize,
    max_chars: usize,
) -> Result<Vec<String>, CliError> {
    let rows = store.all_embed_symbols().map_err(store_error)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let count = limit.max(1).min(rows.len());
    let mut sample: Vec<String> = (0..count)
        .map(|i| {
            let row = &rows[i * rows.len() / count];
            ace_core::embedding::build_embed_text(
                &row.kind,
                &row.name,
                &row.signature,
                row.doc_comment.as_deref(),
                &row.relative_path,
                max_chars,
            )
        })
        .collect();
    sample.sort_by_key(|text| text.encode_utf16().count());
    Ok(sample)
}

/// Times every device x dtype x batch size on one sample, without touching the
/// stored vectors. A combination that fails is a row with an `error`, not a command failure.
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
pub(super) fn cmd_benchmark(
    context: &Context,
    request: &BenchmarkRequest,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
) -> Result<Envelope, CliError> {
    if !request.positionals.is_empty() {
        return Err(usage(BENCHMARK_USAGE));
    }
    let requested = match &request.model {
        Some(model) => Some(model.clone()),
        None => embed::load_embed_string_config(&context.root, "embedModel")?,
    };
    let model = if env.embed.fake {
        ace_core::embedding::FAKE_MODEL
    } else {
        resolve_embed_model(requested.as_deref(), env.embed.env_model.as_deref())
            .map_err(usage)?
            .name
    };
    let device_values = flag_list(&request.devices);
    let dtype_values = flag_list(&request.dtypes);
    let devices = if device_values.is_empty() {
        vec![embed::resolve_device(&context.root, None, &env.embed)?]
    } else {
        device_values
            .iter()
            .map(|value| {
                ace_core::embedding::resolve_embed_device(
                    Some(value),
                    env.embed.env_device.as_deref(),
                )
                .map_err(usage)
            })
            .collect::<Result<_, _>>()?
    };
    let dtypes = if dtype_values.is_empty() {
        vec![embed::resolve_dtype(&context.root, None, &env.embed)?]
    } else {
        dtype_values
            .iter()
            .map(|value| {
                ace_core::embedding::resolve_embed_dtype(
                    Some(value),
                    env.embed.env_dtype.as_deref(),
                )
                .map_err(usage)
            })
            .collect::<Result<_, _>>()?
    };
    let devices = dedupe(devices);
    let dtypes = dedupe(dtypes);
    let batch_values = flag_list(&request.batch_sizes);
    let batch_values: Vec<String> = if batch_values.is_empty() {
        ["1", "32", "64", "128", "256"].map(String::from).to_vec()
    } else {
        batch_values
    };
    let mut batch_sizes: Vec<usize> = Vec::new();
    for value in &batch_values {
        batch_sizes.push(
            ace_core::embedding::parse_positive_integer(value, "Benchmark batch size")
                .map_err(usage)?,
        );
    }
    batch_sizes.sort_unstable();
    batch_sizes.dedup();
    let sample_size = match &request.sample_size {
        Some(value) => ace_core::embedding::parse_positive_integer(value, "Benchmark sample size")
            .map_err(usage)?,
        None => 1024,
    };
    let max_chars = if env.embed.fake {
        ace_core::embedding::FAKE_MAX_CHARS
    } else {
        resolve_embed_model(Some(model), None)
            .map_err(usage)?
            .max_chars
    };
    let largest = batch_sizes.last().copied().unwrap_or(1);
    let sample = embedding_sample(&context.store, sample_size.max(largest), max_chars)?;
    if sample.is_empty() {
        return Err(CliError::new(
            ErrorCode::NotFound,
            "No indexed symbols are available to benchmark.",
        ));
    }

    struct Row {
        device: &'static str,
        dtype: &'static str,
        batch_size: usize,
        load_ms: f64,
        elapsed_ms: f64,
        per_second: f64,
        error: Option<String>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for device in &devices {
        for dtype in &dtypes {
            let load_start = std::time::Instant::now();
            let loaded = loader.load(&LoadRequest {
                model,
                fake: env.embed.fake,
                allow_download: true,
                cache_dir: &env.embed.cache_dir,
                explicit_cache: env.embed.cache_explicit,
                repo_models: embed::repo_models_dir(&context.root, &env.env).as_deref(),
                on_blocked: None,
                network: Some(&env.embed.network),
                threads: env.embed.threads,
                device: *device,
                dtype: *dtype,
                on_download: None,
            });
            let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;
            let mut embedder = match loaded {
                Ok(embedder) => embedder,
                Err(error) => {
                    for &batch_size in &batch_sizes {
                        rows.push(Row {
                            device: device.name(),
                            dtype: dtype.name(),
                            batch_size,
                            load_ms,
                            elapsed_ms: 0.0,
                            per_second: 0.0,
                            error: Some(error.message()),
                        });
                    }
                    continue;
                }
            };
            let warm = &sample[..sample.len().min(8)];
            if let Err(error) = embedder.embed_documents(warm) {
                for &batch_size in &batch_sizes {
                    rows.push(Row {
                        device: device.name(),
                        dtype: dtype.name(),
                        batch_size,
                        load_ms,
                        elapsed_ms: 0.0,
                        per_second: 0.0,
                        error: Some(error.message()),
                    });
                }
                continue;
            }
            for &batch_size in &batch_sizes {
                let started = std::time::Instant::now();
                let run: Result<(), EmbedError> = sample
                    .chunks(batch_size)
                    .try_for_each(|chunk| embedder.embed_documents(chunk).map(|_| ()));
                let wall = started.elapsed().as_secs_f64() * 1000.0;
                rows.push(match run {
                    Ok(()) => {
                        let elapsed = wall.max(0.01);
                        Row {
                            device: device.name(),
                            dtype: dtype.name(),
                            batch_size,
                            load_ms,
                            elapsed_ms: elapsed,
                            per_second: sample.len() as f64 * 1000.0 / elapsed,
                            error: None,
                        }
                    }
                    Err(error) => Row {
                        device: device.name(),
                        dtype: dtype.name(),
                        batch_size,
                        load_ms,
                        elapsed_ms: wall,
                        per_second: 0.0,
                        error: Some(error.message()),
                    },
                });
            }
        }
    }
    let best = rows
        .iter()
        .filter(|row| row.error.is_none())
        .fold(None::<&Row>, |winner, row| match winner {
            Some(w) if w.per_second >= row.per_second => Some(w),
            _ => Some(row),
        });
    let results: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut object = Map::new();
            object.insert("device".into(), json!(row.device));
            object.insert("dtype".into(), json!(row.dtype));
            object.insert("batchSize".into(), json!(row.batch_size));
            object.insert("modelLoadMs".into(), json!(row.load_ms));
            object.insert("elapsedMs".into(), json!(row.elapsed_ms));
            object.insert("symbolsPerSecond".into(), json!(row.per_second));
            if let Some(error) = &row.error {
                object.insert("error".into(), json!(error));
            }
            Value::Object(object)
        })
        .collect();
    let mut data = Map::new();
    data.insert("model".into(), json!(model));
    data.insert("sampleSize".into(), json!(sample.len()));
    data.insert("results".into(), Value::Array(results));
    if let Some(best) = best {
        data.insert(
            "recommended".into(),
            json!({
                "device": best.device,
                "dtype": best.dtype,
                "batchSize": best.batch_size,
                "symbolsPerSecond": best.per_second,
            }),
        );
    }
    Ok(envelope(
        context,
        "benchmark",
        Value::Object(data),
        Vec::new(),
        json!({}),
    ))
}
