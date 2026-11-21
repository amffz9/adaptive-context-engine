//! `ace query`.

use super::shared::{
    SourceLines, envelope, insert_from, not_found_or_no_match, parse_kinds, parse_max, required,
    resolve_from,
};
use super::{Context, RunEnv};
use crate::embed::{self};
use crate::errors::{internal, store_error, usage};
use crate::host::IndexHost;
use crate::indexer::IndexHooks;
use crate::query;
use ace_core::embedding::{EmbedDevice, EmbedDtype};
use ace_core::envelope::QueryMode;
use ace_core::envelope::{CliError, Envelope, ErrorCode, Suggestion};
use ace_core::relevance::build_query_terms;
use ace_core::request::QueryTextRequest;
use ace_embed::{EmbedError, EmbedderLoader, LoadRequest};
use ace_store::Store;
use ace_store::vectors::{DenseHit, nearest};
use serde_json::{Map, Value, json};
use std::path::Path;

const QUERY_USAGE: &str = "Usage: ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--device name] [--explain] [--json] [--quiet]";

/// Written to stderr (unless `--quiet`) when the gate finds no usable vectors.
const EMBED_NOTICE: &str = "ace: run \"ace embed\" to enable semantic results";

/// For each symbol result that matched a query word only in its body, the line of
/// the symbol with the most matched query words (first on a tie) and its text, so the answer to "where
/// is this text" needs no read.
fn body_match_lines(
    context: &Context,
    results: &[ace_core::envelope::QueryMatch],
) -> Vec<Option<(u32, String)>> {
    let mut out = vec![None; results.len()];
    let mut lines = SourceLines::new(&context.root);
    for (slot, result) in out.iter_mut().zip(results) {
        let (Some(start), Some(name)) = (result.line, result.symbol.as_deref()) else {
            continue;
        };
        if !result.matched_on.iter().any(|m| m.starts_with("body:")) {
            continue;
        }
        // Every matched word counts toward a line, not only the body-only ones.
        let words: Vec<String> = result
            .matched_tokens
            .iter()
            .map(|w| w.to_lowercase())
            .collect();
        let Ok(Some(file)) = context.store.file_by_path(&result.file) else {
            continue;
        };
        let Some(end) = file
            .symbols
            .iter()
            .find(|s| s.line_start == start && s.name == name)
            .map(|s| s.line_end)
        else {
            continue;
        };
        let mut best: Option<(usize, u32, String)> = None;
        for line in start..=end {
            let Some(text) = lines.line(&result.file, line) else {
                break;
            };
            let lower = text.to_lowercase();
            let hits = words.iter().filter(|w| lower.contains(w.as_str())).count();
            if hits > 0 && best.as_ref().is_none_or(|(most, _, _)| hits > *most) {
                best = Some((hits, line, text));
            }
        }
        *slot = best.map(|(_, line, text)| (line, text));
    }
    out
}

/// Index meta key set once the embed notice has been shown for this index.
const META_EMBED_NOTICE_SHOWN: &str = "embedNoticeShown";

/// Whether the "run ace embed" notice should be written: only the first time per index that it
/// reaches the user (an agent that runs `query` many times reads it once).
fn embed_notice_due(store: &mut Store, hooks: &dyn IndexHooks) -> bool {
    if matches!(store.get_meta(META_EMBED_NOTICE_SHOWN), Ok(Some(_))) {
        return false;
    }
    if hooks.shows_notices() {
        // Best effort: a failed write only means the notice shows again next time.
        let _ = store.set_meta(META_EMBED_NOTICE_SHOWN, "1");
    }
    true
}

/// Written to stderr (unless `--quiet`) when vectors exist but the model cannot be loaded.
const MODEL_UNAVAILABLE_NOTICE: &str =
    "ace: embedding model unavailable, using lexical search (run \"ace embed\")";

/// Loads the index's model without downloading and embeds the query verbatim. Refused model
/// reads are reported through `hooks` with what the query does instead.
#[expect(
    clippy::too_many_arguments,
    reason = "the load inputs; grouped when the query path moves into the server core"
)]
fn embed_query_text(
    model: &str,
    dtype: EmbedDtype,
    device: EmbedDevice,
    query: &str,
    root: &Path,
    embed_only: bool,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Vec<f32>, EmbedError> {
    let repo_models = embed::repo_models_dir(root, &env.env);
    let refused = std::cell::RefCell::new(Vec::new());
    let note_refused =
        |blocked: &ace_embed::resolve::Blocked| refused.borrow_mut().push(blocked.clone());
    let loaded = loader.load(&LoadRequest {
        model,
        fake: env.embed.fake,
        allow_download: false,
        cache_dir: &env.embed.cache_dir,
        explicit_cache: env.embed.cache_explicit,
        repo_models: repo_models.as_deref(),
        on_blocked: Some(&note_refused),
        network: Some(&env.embed.network),
        threads: env.embed.threads,
        device,
        dtype,
        on_download: None,
    });
    embed::report_model_blocks(
        hooks,
        root,
        repo_models.is_some(),
        refused.into_inner(),
        if loaded.is_ok() {
            "Loaded the model from elsewhere"
        } else if embed_only {
            "No embedding search is possible"
        } else {
            "Using lexical search"
        },
        &env.embed.cache_dir,
    );
    loaded?.embed_query(query)
}

/// The query gate: the mode and the dense hits, or the `--embed-only`
/// failures; notices go through `hooks`.
#[expect(
    clippy::too_many_arguments,
    reason = "predates the 7-parameter limit; group the parameters when the function is next changed"
)]
fn dense_gate(
    root: &Path,
    store: &mut Store,
    host: &dyn IndexHost,
    request: &QueryTextRequest,
    query: &str,
    max: usize,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<(QueryMode, Vec<DenseHit>), CliError> {
    if request.no_embed || request.exact {
        return Ok((QueryMode::Lexical, Vec::new()));
    }
    let status = store.embedding_status().map_err(store_error)?;
    let has_vectors = status.model.is_some()
        && status.total > 0
        && status.embedded as f64 / status.total as f64 >= 0.5;
    let Some(model) = status.model.clone().filter(|_| has_vectors) else {
        if request.embed_only {
            return Err(CliError::new(
                ErrorCode::EmbedUnavailable,
                if status.model.is_none() {
                    "No embeddings in the index. Run \"ace embed\" first.".to_string()
                } else {
                    format!(
                        "Only {}/{} symbols are embedded. Run \"ace embed\" to finish.",
                        status.embedded, status.total
                    )
                },
            ));
        }
        if embed_notice_due(store, hooks) {
            hooks.notice(EMBED_NOTICE);
        }
        return Ok((QueryMode::Lexical, Vec::new()));
    };
    // The query is embedded at the precision the index was embedded with; the device follows
    // `--device`, `.ace.json` `embedDevice`, `ACE_EMBED_DEVICE`.
    let dtype = status
        .dtype
        .as_deref()
        .and_then(ace_core::embedding::parse_embed_dtype)
        .unwrap_or_default();
    let device = embed::resolve_device(root, request.device.as_deref(), &env.embed)?;
    let loaded = embed_query_text(
        &model,
        dtype,
        device,
        query,
        root,
        request.embed_only,
        env,
        loader,
        hooks,
    );
    let query_vector = match loaded {
        Ok(vector) => vector,
        Err(error) => {
            let unavailable = match &error {
                EmbedError::Unavailable { .. } => {
                    embed::embed_unavailable_error(&error, &env.embed.cache_dir)
                }
                // A stored model outside the registry (e.g. `fake` queried without
                // `ACE_EMBEDDER=fake`) is unavailable, not an internal error.
                EmbedError::UnknownModel(name) => CliError::new(
                    ErrorCode::EmbedUnavailable,
                    format!(
                        "{} {name} could not be loaded (run \"ace embed\" to embed the index \
                             with a supported model): {}",
                        ace_embed::EMBED_MODEL_UNAVAILABLE,
                        error.message()
                    ),
                ),
                _ => return Err(internal(error.message())),
            };
            if request.embed_only {
                return Err(unavailable);
            }
            hooks.notice(MODEL_UNAVAILABLE_NOTICE);
            return Ok((QueryMode::Lexical, Vec::new()));
        }
    };
    let dense = match host.vector_matrix(store).map_err(store_error)? {
        Some(matrix) => {
            if query_vector.len() != matrix.dim {
                return Err(internal(format!(
                    "Query vector is {}-dim; index is {}-dim",
                    query_vector.len(),
                    matrix.dim
                )));
            }
            nearest(&matrix, &query_vector, max.saturating_mul(4).max(200))
        }
        None => Vec::new(),
    };
    let mode = if request.embed_only {
        QueryMode::Dense
    } else {
        QueryMode::Hybrid
    };
    Ok((mode, dense))
}

/// `ace query`: validates the request in a fixed order, then seeds, scores and orders the results.
pub(super) fn cmd_query(
    context: &mut Context,
    request: &QueryTextRequest,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let query = required(&request.query, QUERY_USAGE)?;
    let from = resolve_from(&context.root, request.from.as_deref());
    let kinds = parse_kinds(&request.kinds)?;
    if request.symbols_only && request.files_only {
        return Err(usage(
            "Use either --symbols-only or --files-only, not both.",
        ));
    }
    if request.no_embed && request.embed_only {
        return Err(usage("Use either --no-embed or --embed-only, not both."));
    }
    if request.embed_only && request.exact {
        return Err(usage(
            "--exact is a lexical match; it cannot be combined with --embed-only.",
        ));
    }
    // `--max=` is a usage error, so an explicit `--max` is always a valid one.
    let max_explicit = request.max.is_some();
    let max = parse_max(request.max.as_deref(), 5)?;
    let (mode, dense) = dense_gate(
        &context.root,
        &mut context.store,
        context.host.as_ref(),
        request,
        query,
        max,
        env,
        loader,
        hooks,
    )?;
    hooks.answered(mode.as_str());
    let store = &context.store;

    let terms = build_query_terms(query);
    let candidates = query::seed_candidates(store, &terms, max, &dense).map_err(store_error)?;
    let results = query::run_query(
        &candidates,
        &query::QueryOptions {
            query,
            from: from.as_deref(),
            max,
            exact: request.exact,
            kinds: &kinds,
            symbols_only: request.symbols_only,
            files_only: request.files_only,
            apply_score_cutoff: !max_explicit,
            mode,
            dense: &dense,
        },
    );
    if results.is_empty() {
        return Err(not_found_or_no_match(
            request.exact,
            format!("No query results for \"{query}\"."),
        ));
    }

    let suggestions = results
        .iter()
        .take(3)
        .map(|result| Suggestion {
            label: "follow-up".to_string(),
            command: result.suggested_command.clone(),
        })
        .collect();
    let count = results.len();
    let match_lines = body_match_lines(context, &results);
    let mut results_value =
        serde_json::to_value(&results).map_err(|error| internal(error.to_string()))?;
    if let Some(array) = results_value.as_array_mut() {
        for (result, found) in array.iter_mut().zip(match_lines) {
            if let (Some((line, text)), Some(map)) = (found, result.as_object_mut()) {
                map.insert("matchLine".into(), json!(line));
                map.insert("matchText".into(), Value::String(text));
            }
        }
    }
    let mut data = Map::new();
    data.insert("query".into(), Value::String(query.to_string()));
    insert_from(&mut data, &from);
    data.insert("explain".into(), Value::Bool(request.explain));
    data.insert("mode".into(), Value::String(mode.as_str().to_string()));
    data.insert("results".into(), results_value);
    Ok(envelope(
        context,
        "query",
        Value::Object(data),
        suggestions,
        json!({"resultCount": count}),
    ))
}
