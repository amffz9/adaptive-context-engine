//! `ace debug dump-index`.

use super::{RunEnv, open_context};
use crate::errors::{internal, store_error};
use crate::indexer::IndexHooks;
use ace_core::envelope::CliError;
use ace_core::request::Request;
use serde_json::{Value, json};
use std::path::Path;

/// `ace debug dump-index`: brings the index up to date, then returns the `ace-index-dump/1` text
/// (header line, then one JSON line per file in code-point path order).
pub fn dump_index(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<String, CliError> {
    let context = open_context(request, cwd, env, hooks, true)?;
    let mut lines: Vec<String> = Vec::new();
    let mut failure: Option<String> = None;
    context
        .store
        .for_each_file(&mut |file| {
            let symbols: Vec<Value> = file
                .symbols
                .iter()
                .map(|symbol| {
                    json!({
                        "name": symbol.name,
                        "kind": symbol.kind.as_str(),
                        "lineStart": symbol.line_start,
                        "lineEnd": symbol.line_end,
                        "docComment": symbol.doc_comment,
                        "signature": symbol.signature,
                        "tokens": symbol.tokens,
                        "signatureTokens": symbol.signature_tokens,
                        "children": symbol.children,
                        "exported": symbol.exported,
                        "parent": symbol.parent,
                    })
                })
                .collect();
            let imports: Vec<Value> = file
                .imports
                .iter()
                .map(|import| {
                    let bindings = match &import.bindings {
                        Some(bindings) => serde_json::to_value(bindings).unwrap_or_else(|error| {
                            failure = Some(error.to_string());
                            Value::Null
                        }),
                        None => json!([]),
                    };
                    json!({
                        "source": import.source,
                        "names": import.names,
                        "bindings": bindings,
                        "line": import.line,
                    })
                })
                .collect();
            let refs: Vec<Value> = file
                .references
                .iter()
                .map(|reference| {
                    json!({
                        "kind": serde_json::to_value(reference.kind).unwrap_or(Value::Null),
                        "name": reference.name,
                        "line": reference.line,
                        "column": reference.column,
                        "source": reference.source,
                        "contextSymbol": reference.context_symbol,
                    })
                })
                .collect();
            lines.push(
                json!({
                    "path": file.relative_path,
                    "tokens": file.total_tokens,
                    "symbols": symbols,
                    "imports": imports,
                    "refs": refs,
                })
                .to_string(),
            );
        })
        .map_err(store_error)?;
    if let Some(message) = failure {
        return Err(internal(message));
    }
    let mut out = json!({"format": "ace-index-dump/1", "files": lines.len()}).to_string();
    out.push('\n');
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}
