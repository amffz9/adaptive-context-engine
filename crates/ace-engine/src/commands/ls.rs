//! `ace ls`.

use super::Context;
use super::shared::envelope;
use crate::errors::store_error;
use crate::indexer::node_relative;
use crate::location::resolve_against;
use ace_core::envelope::{CliError, Envelope, ErrorCode};
use ace_core::request::LsRequest;
use serde_json::json;

pub(super) fn cmd_ls(context: &Context, request: &LsRequest) -> Result<Envelope, CliError> {
    let dir = match request.dir.as_deref().filter(|text| !text.is_empty()) {
        Some(dir) => resolve_against(&context.root, dir),
        None => context.root.clone(),
    };
    let dir_text = dir.to_string_lossy().into_owned();
    let prefix = node_relative(&context.root, &dir);
    let base_parts = prefix.split('/').filter(|part| !part.is_empty()).count();
    let rows = context.store.list_directory(&prefix).map_err(store_error)?;
    let mut files = Vec::new();
    for file in rows {
        let parts = file
            .relative_path
            .split('/')
            .filter(|part| !part.is_empty())
            .count();
        let depth = parts as i64 - base_parts as i64 - 1;
        if !request.tree && depth > 0 {
            continue;
        }
        let symbols: Vec<String> = file
            .symbols
            .iter()
            .map(|symbol| {
                format!(
                    "{} {}{}",
                    symbol.kind.as_str(),
                    symbol.name,
                    if symbol.exported { " (exported)" } else { "" }
                )
            })
            .collect();
        files.push(json!({
            "relativePath": file.relative_path,
            "symbolCount": symbols.len(),
            "totalTokens": file.total_tokens,
            "symbols": symbols,
            "depth": depth,
            "parsed": file.parsed,
        }));
    }
    if files.is_empty() {
        return Err(CliError::new(
            ErrorCode::NotFound,
            format!("No indexed files in \"{dir_text}\"."),
        ));
    }
    let count = files.len();
    Ok(envelope(
        context,
        "ls",
        json!({"dir": dir_text, "tree": request.tree, "files": files}),
        Vec::new(),
        json!({"resultCount": count}),
    ))
}
