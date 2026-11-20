//! `ace search`.

use super::Context;
use super::shared::{
    PathFilter, envelope, hidden_suffix, insert_from, insert_more, insert_within, keeps,
    not_found_or_no_match, outside_in, parse_kinds, parse_max, required, resolve_from,
};
use crate::errors::store_error;
use crate::ranking::{self, RankOptions};
use ace_core::envelope::{CliError, Envelope, Suggestion};
use ace_core::relevance::tokenize_text;
use ace_core::request::QueryRequest;
use serde_json::{Map, Value, json};

const SEARCH_USAGE: &str = "Usage: ace search <query> [--max N] [--kinds class,method,property] [--exact] [--all] [--from path] [--json] [--quiet]";

pub(super) fn cmd_search(context: &Context, request: &QueryRequest) -> Result<Envelope, CliError> {
    let query = required(&request.query, SEARCH_USAGE)?;
    let exact = request.exact;
    let from = resolve_from(&context.root, request.from.as_deref());
    let kinds = parse_kinds(&request.kinds)?;
    let options = RankOptions {
        exact,
        kinds,
        from: from.clone(),
        max: usize::MAX,
    };
    let store = &context.store;
    let mut load = |text: &str| store.search_candidates(text, &tokenize_text(text));
    let mut results =
        ranking::rank_symbols_with(&mut load, query, &options).map_err(store_error)?;
    let within = PathFilter::new(&request.within)?;
    let mut hidden = 0;
    if within.is_some() {
        let mut outside: Vec<_> = results
            .iter()
            .filter(|result| !keeps(&within, &result.relative_path))
            .cloned()
            .collect();
        if !request.all {
            ranking::trim_to_exact_matches(&mut outside);
        }
        hidden = outside.len();
        results.retain(|result| keeps(&within, &result.relative_path));
    }
    // A whole-name hit answers the question; `--all` keeps the long tail.
    let trimmed = if request.all {
        0
    } else {
        ranking::trim_to_exact_matches(&mut results)
    };
    // How many ranked results `--max` left out, reported so the cut is visible.
    let ranked = results.len();
    results.truncate(parse_max(request.max.as_deref(), 20)?);
    let more = ranked - results.len();
    if results.is_empty() {
        return Err(not_found_or_no_match(
            exact,
            format!(
                "No symbols matching \"{query}\" found{}.",
                hidden_suffix(hidden)
            ),
        ));
    }
    let matches: Vec<Value> = results
        .iter()
        .map(|result| {
            json!({
                "file": result.relative_path,
                "lineStart": result.symbol.line_start,
                "lineEnd": result.symbol.line_end,
                "kind": result.symbol.kind.as_str(),
                "name": result.symbol.name,
                "signature": result.symbol.signature,
                "exported": result.symbol.exported,
                "score": result.score,
                "reasons": result.reasons,
                "tokens": result.symbol.tokens,
                "nameMatch": result.name_match,
            })
        })
        .collect();
    let mut data = Map::new();
    data.insert("query".into(), Value::String(query.to_string()));
    data.insert("exact".into(), Value::Bool(exact));
    insert_from(&mut data, &from);
    insert_within(&mut data, &request.within);
    data.insert(
        "nameMatched".into(),
        Value::Bool(results.iter().any(|result| result.name_match)),
    );
    data.insert("results".into(), Value::Array(matches));
    let suggestions = results
        .iter()
        .take(3)
        .map(|result| Suggestion {
            label: format!("inspect {}", result.symbol.name),
            command: format!(
                "ace inspect {} --symbol {}",
                result.relative_path, result.symbol.name
            ),
        })
        .collect();
    let mut stats = json!({"resultCount": results.len()});
    insert_more(&mut stats, more);
    outside_in(&mut stats, hidden);
    if trimmed > 0 {
        stats["trimmed"] = json!(trimmed);
    }
    Ok(envelope(
        context,
        "search",
        Value::Object(data),
        suggestions,
        stats,
    ))
}
