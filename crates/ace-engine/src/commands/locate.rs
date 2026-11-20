//! `ace locate`.

use super::Context;
use super::shared::{
    envelope, insert_from, insert_more, not_found_or_no_match, parse_max, required, resolve_from,
};
use crate::errors::store_error;
use crate::ranking::{self, RankOptions};
use ace_core::envelope::{CliError, Envelope, Suggestion};
use ace_core::request::QueryRequest;
use ace_store::StoreError;
use serde_json::{Map, Value, json};

const LOCATE_USAGE: &str =
    "Usage: ace locate <path-fragment> [--max N] [--exact] [--from path] [--json] [--quiet]";

pub(super) fn cmd_locate(context: &Context, request: &QueryRequest) -> Result<Envelope, CliError> {
    let query = required(&request.query, LOCATE_USAGE)?;
    let exact = request.exact;
    let from = resolve_from(&context.root, request.from.as_deref());
    let store = &context.store;
    let paths = store
        .locate_candidates(query, &ranking::path_query_tokens(query))
        .map_err(store_error)?;
    let mut all_error: Option<StoreError> = None;
    let mut all_paths = || match store.all_files() {
        Ok(rows) => rows.into_iter().map(|row| row.relative_path).collect(),
        Err(error) => {
            all_error = Some(error);
            Vec::new()
        }
    };
    let options = RankOptions {
        exact,
        kinds: Vec::new(),
        from: from.clone(),
        max: usize::MAX,
    };
    let mut results = ranking::rank_files_with_fallback(&paths, &mut all_paths, query, &options);
    if let Some(error) = all_error {
        return Err(store_error(error));
    }
    // `C2`: how many ranked results `--max` left out, reported so the cut is visible.
    let ranked = results.len();
    results.truncate(parse_max(request.max.as_deref(), 20)?);
    let more = ranked - results.len();
    if results.is_empty() {
        return Err(not_found_or_no_match(
            exact,
            format!("No indexed files matching \"{query}\" found."),
        ));
    }
    let rows: Vec<Value> = results
        .iter()
        .map(|result| {
            json!({
                "file": result.relative_path,
                "score": result.score,
                "matchedOn": result.reasons,
                "suggestedCommand": format!("ace inspect {}", result.relative_path),
            })
        })
        .collect();
    let mut data = Map::new();
    data.insert("query".into(), Value::String(query.to_string()));
    data.insert("exact".into(), Value::Bool(exact));
    insert_from(&mut data, &from);
    data.insert("results".into(), Value::Array(rows));
    let suggestions = results
        .iter()
        .take(3)
        .map(|result| Suggestion {
            label: format!("inspect {}", result.relative_path),
            command: format!("ace inspect {}", result.relative_path),
        })
        .collect();
    Ok(envelope(
        context,
        "locate",
        Value::Object(data),
        suggestions,
        {
            let mut stats = json!({"resultCount": results.len()});
            insert_more(&mut stats, more);
            stats
        },
    ))
}
