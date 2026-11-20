//! `ace stats`.

use super::Context;
use super::shared::envelope;
use crate::errors::store_error;
use ace_core::envelope::{CliError, Envelope};
use ace_core::text::{compare_code_points, js_round};
use serde_json::{Value, json};

fn language_key(relative_path: &str) -> String {
    let name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    match name.rfind('.') {
        Some(dot) if dot + 1 < name.len() => name[dot + 1..].to_string(),
        _ => "?".to_string(),
    }
}

pub(super) fn cmd_stats(context: &Context) -> Result<Envelope, CliError> {
    let stats = context.store.stats().map_err(store_error)?;
    let vectors = context.store.embedding_status().map_err(store_error)?;
    let savings_pct = if stats.total_tokens > 0 {
        js_round((1.0 - stats.signature_tokens as f64 / stats.total_tokens as f64) * 100.0) as i64
    } else {
        0
    };
    let mut counts: Vec<(String, u64)> = Vec::new();
    for path in &stats.relative_paths {
        let key = language_key(path);
        match counts.iter_mut().find(|(extension, _)| *extension == key) {
            Some((_, count)) => *count += 1,
            None => counts.push((key, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| compare_code_points(&a.0, &b.0)));
    let languages: Vec<Value> = counts
        .into_iter()
        .map(|(extension, files)| json!({"extension": extension, "files": files}))
        .collect();
    let data = json!({
        "project": context.root.to_string_lossy(),
        "indexedFiles": stats.files,
        "totalSymbols": stats.symbols,
        "fullReadTokens": stats.total_tokens,
        "signatureTokens": stats.signature_tokens,
        "savingsPct": savings_pct,
        "languages": languages,
        "parsedFiles": stats.files - stats.raw_files,
        "rawFiles": stats.raw_files,
        "rawFileTokens": stats.raw_file_tokens,
        "vectors": {
            "model": vectors.model,
            "dtype": vectors.dtype,
            "dim": vectors.dim,
            "embedded": vectors.embedded,
            "total": vectors.total,
        },
    });
    Ok(envelope(
        context,
        "stats",
        data,
        Vec::new(),
        json!({
            "indexedFiles": stats.files,
            "indexedSymbols": stats.symbols,
            "cacheElapsedMs": context.init.elapsed_ms,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_keys_follow_the_oracle() {
        assert_eq!(language_key("src/a.ts"), "ts");
        assert_eq!(language_key("src/Makefile"), "?");
        assert_eq!(language_key("x."), "?");
        assert_eq!(language_key(".env"), "env");
    }
}
