//! `ace inspect`.

use super::shared::{envelope, parse_kinds, required};
use super::{Context, RunEnv};
use crate::errors::{internal, store_error, usage};
use crate::indexer::{self, IndexHooks};
use crate::location::resolve_against;
use ace_core::RetrievalLevel;
use ace_core::envelope::{CliError, Envelope, ErrorCode};
use ace_core::extensions::extension_of;
use ace_core::request::InspectRequest;
use ace_core::text::js_trim;
use serde_json::{Map, Value, json};

const INSPECT_USAGE: &str = "Usage: ace inspect <file> [--level L0|L1|L2|L3] [--symbols a,b | --symbol a --symbol b] [--kinds class,method,property] [--json] [--quiet] [--root path]";

pub(super) fn cmd_inspect(
    context: &mut Context,
    request: &InspectRequest,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let file = required(&request.file, INSPECT_USAGE)?;
    let raw_level = request.level.as_deref().filter(|text| !text.is_empty());
    let level = match raw_level.map(str::to_uppercase).as_deref() {
        None | Some("L1") => RetrievalLevel::L1,
        Some("L0") => RetrievalLevel::L0,
        Some("L2") => RetrievalLevel::L2,
        Some("L3") => RetrievalLevel::L3,
        Some(_) => {
            return Err(usage(format!(
                "Invalid --level value: {}. Must be one of L0, L1, L2, L3.",
                raw_level.unwrap_or("")
            )));
        }
    };
    let symbols: Vec<String> = request
        .symbols
        .iter()
        .map(|symbol| js_trim(symbol).to_string())
        .filter(|symbol| !symbol.is_empty())
        .collect();
    let kinds = parse_kinds(&request.kinds)?;

    let resolved = resolve_against(&context.root, file);
    let resolved_text = resolved.to_string_lossy().into_owned();
    let metadata = std::fs::metadata(&resolved).map_err(|_| {
        CliError::new(
            ErrorCode::NotFound,
            format!("File not found: {resolved_text}"),
        )
    })?;
    if !metadata.is_file() {
        return Err(CliError::new(
            ErrorCode::NotFound,
            format!("Not a file: {resolved_text}"),
        ));
    }
    if !ace_lang::has_language(&extension_of(&resolved_text)) {
        return Err(CliError::new(
            ErrorCode::Unsupported,
            format!("Unsupported file type: {resolved_text}"),
        ));
    }

    // Everything past validation is reported as an internal error.
    let inspected = (|| -> Result<(String, Value, u32), CliError> {
        let validated = indexer::validate_file(
            &context.root,
            &mut context.store,
            &resolved,
            hooks,
            context.host.as_ref(),
            &env.index,
        )?;
        if validated.indexed {
            context.host.wrote_outside_refresh(&context.store);
        }
        let indexed = context
            .store
            .file_by_path(&validated.relative_path)
            .map_err(store_error)?
            .ok_or_else(|| {
                internal(format!(
                    "File not found or unsupported language: {resolved_text}"
                ))
            })?;
        let content =
            crate::inspect_render::render(level, &indexed, &validated.source, &symbols, &kinds);
        let tokens = crate::inspect_render::estimated_tokens(&content);
        let level_name = match level {
            RetrievalLevel::L0 => "L0",
            RetrievalLevel::L1 => "L1",
            RetrievalLevel::L2 => "L2",
            RetrievalLevel::L3 => "L3",
        };
        let mut data = Map::new();
        data.insert("file".into(), Value::String(indexed.relative_path.clone()));
        data.insert("level".into(), Value::String(level_name.into()));
        if !symbols.is_empty() {
            data.insert("symbols".into(), json!(symbols));
        }
        if !kinds.is_empty() {
            let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
            data.insert("kinds".into(), json!(names));
        }
        data.insert("content".into(), Value::String(content));
        Ok((indexed.relative_path, Value::Object(data), tokens))
    })();
    let (_, data, tokens) = inspected.map_err(|error| internal(error.message))?;
    Ok(envelope(
        context,
        "inspect",
        data,
        Vec::new(),
        json!({"estimatedTokens": tokens, "returnedTokens": tokens}),
    ))
}
