//! `ace inspect`: one file, or several in one call (`ace inspect a.rs b.rs`).

use super::shared::{envelope, parse_kinds, required};
use super::{Context, RunEnv};
use crate::errors::{internal, store_error, usage};
use crate::indexer::{self, IndexHooks};
use crate::location::resolve_against;
use ace_core::envelope::{CliError, Envelope, ErrorCode};
use ace_core::extensions::extension_of;
use ace_core::request::InspectRequest;
use ace_core::text::js_trim;
use ace_core::{RetrievalLevel, SymbolKind, estimate_tokens};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

const INSPECT_USAGE: &str = "Usage: ace inspect <file> [more files...] [--level L0|L1|L2|L3] [--symbols a,b | --symbol a --symbol b] [--kinds class,method,property] [--json] [--quiet] [--root path]";

/// The most tokens (estimated) a call with several files returns. Files are taken in the order
/// given; the first one is always shown, and the first file that would go past the limit is left
/// out with every file after it. About 28,000 characters, under the 30,000 at which agent shells
/// commonly cut a tool's output.
pub const INSPECT_BUDGET_TOKENS: u32 = 8_000;

/// How many left-out paths the text line names before it says how many more there are.
const OMITTED_NAMED: usize = 20;

/// The flags of one `inspect` call, validated once and applied to every file.
struct Options {
    level: RetrievalLevel,
    symbols: Vec<String>,
    kinds: Vec<SymbolKind>,
}

impl Options {
    fn parse(request: &InspectRequest) -> Result<Self, CliError> {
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
        Ok(Options {
            level,
            symbols,
            kinds,
        })
    }

    fn level_name(&self) -> &'static str {
        match self.level {
            RetrievalLevel::L0 => "L0",
            RetrievalLevel::L1 => "L1",
            RetrievalLevel::L2 => "L2",
            RetrievalLevel::L3 => "L3",
        }
    }

    /// `symbols` and `kinds` as `data` keys, when given.
    fn insert_filters(&self, data: &mut Map<String, Value>) {
        if !self.symbols.is_empty() {
            data.insert("symbols".into(), json!(self.symbols));
        }
        if !self.kinds.is_empty() {
            let names: Vec<&str> = self.kinds.iter().map(|kind| kind.as_str()).collect();
            data.insert("kinds".into(), json!(names));
        }
    }
}

/// The path of `file` under the root, once it is known to be a file of a supported language.
fn checked_path(context: &Context, file: &str) -> Result<PathBuf, CliError> {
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
    Ok(resolved)
}

/// One file's `data` (`file`, `level`, the filters, `content`) and its estimated tokens, after
/// indexing it when it changed. Errors come back as the step that failed returned them.
fn render_file(
    context: &mut Context,
    options: &Options,
    resolved: &std::path::Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<(Value, u32), CliError> {
    let validated = indexer::validate_file(
        &context.root,
        &mut context.store,
        resolved,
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
                "File not found or unsupported language: {}",
                resolved.to_string_lossy()
            ))
        })?;
    let content = crate::inspect_render::render(
        options.level,
        &indexed,
        &validated.source,
        &options.symbols,
        &options.kinds,
    );
    let tokens = crate::inspect_render::estimated_tokens(&content);
    let mut data = Map::new();
    data.insert("file".into(), Value::String(indexed.relative_path));
    data.insert("level".into(), Value::String(options.level_name().into()));
    options.insert_filters(&mut data);
    data.insert("content".into(), Value::String(content));
    Ok((Value::Object(data), tokens))
}

pub(super) fn cmd_inspect(
    context: &mut Context,
    request: &InspectRequest,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let file = required(&request.file, INSPECT_USAGE)?;
    let options = Options::parse(request)?;
    let resolved = checked_path(context, file)?;
    // Everything past validation is reported as an internal error.
    let (data, tokens) = render_file(context, &options, &resolved, env, hooks)
        .map_err(|error| internal(error.message))?;
    Ok(envelope(
        context,
        "inspect",
        data,
        Vec::new(),
        json!({"estimatedTokens": tokens, "returnedTokens": tokens}),
    ))
}

/// `inspect a b c`: each path in the order given (a repeated path once), with the flags applied
/// to every file. `data.files` holds, per path, its `data` and `stats` as a one-file call returns
/// them, or its `error`, so one missing file does not fail the others; past
/// [`INSPECT_BUDGET_TOKENS`] the remaining paths go to `data.omitted` unread. The call fails
/// only when no file could be shown: its error is the first file's, its message every file's.
pub(super) fn cmd_inspect_many(
    context: &mut Context,
    request: &InspectRequest,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let first = required(&request.file, INSPECT_USAGE)?;
    let options = Options::parse(request)?;
    let mut seen = HashSet::new();
    let paths: Vec<&str> = std::iter::once(first)
        .chain(request.more.iter().map(String::as_str))
        .filter(|path| !path.is_empty() && seen.insert(*path))
        .collect();
    let mut files: Vec<Value> = Vec::new();
    let mut errors: Vec<CliError> = Vec::new();
    let (mut used, mut shown) = (0u32, 0usize);
    let mut omitted: Vec<&str> = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let result = checked_path(context, path).and_then(|resolved| {
            render_file(context, &options, &resolved, env, hooks).map_err(|error| {
                match error.code {
                    ErrorCode::Cancelled => error,
                    _ => internal(error.message),
                }
            })
        });
        let (entry, tokens) = match result {
            Ok((data, tokens)) => (
                json!({
                    "path": path,
                    "data": data,
                    "stats": {"estimatedTokens": tokens, "returnedTokens": tokens},
                }),
                tokens,
            ),
            Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
            Err(error) => {
                let tokens = estimate_tokens(&error.message);
                let entry = json!({"path": path, "error": error.to_body()});
                errors.push(error);
                (entry, tokens)
            }
        };
        if !files.is_empty() && used.saturating_add(tokens) > INSPECT_BUDGET_TOKENS {
            omitted.extend(&paths[index..]);
            break;
        }
        used = used.saturating_add(tokens);
        if entry.get("data").is_some() {
            shown += 1;
        }
        files.push(entry);
    }
    if shown == 0 {
        return Err(all_failed(&paths, &errors, &omitted));
    }
    let mut data = Map::new();
    data.insert("level".into(), Value::String(options.level_name().into()));
    options.insert_filters(&mut data);
    data.insert("files".into(), Value::Array(files));
    data.insert("omitted".into(), json!(omitted));
    let stats = json!({
        "files": paths.len(),
        "inspected": shown,
        "errors": errors.len(),
        "omitted": omitted.len(),
        "estimatedTokens": used,
        "returnedTokens": used,
        "budgetTokens": INSPECT_BUDGET_TOKENS,
    });
    Ok(envelope(
        context,
        "inspect",
        Value::Object(data),
        Vec::new(),
        stats,
    ))
}

/// The error of a call in which no file could be shown: the first file's code, and one line per
/// file (and for the files left out).
fn all_failed(paths: &[&str], errors: &[CliError], omitted: &[&str]) -> CliError {
    let code = errors
        .first()
        .map_or(ErrorCode::NotFound, |error| error.code);
    let mut lines: Vec<String> = paths
        .iter()
        .zip(errors)
        .map(|(path, error)| format!("{path}: {}", error.message))
        .collect();
    if !omitted.is_empty() {
        lines.push(omitted_line(omitted));
    }
    CliError::new(code, lines.join("\n"))
}

/// The closing line for the paths a call with several files left out.
pub fn omitted_line<S: AsRef<str>>(omitted: &[S]) -> String {
    let named: Vec<&str> = omitted
        .iter()
        .take(OMITTED_NAMED)
        .map(AsRef::as_ref)
        .collect();
    let more = omitted.len().saturating_sub(OMITTED_NAMED);
    let rest = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!(
        "({} more file(s) not inspected, output limit of ~{INSPECT_BUDGET_TOKENS} tokens reached: {}{rest}. Inspect them in another call, or narrow with --level L0, --symbol or --kinds.)",
        omitted.len(),
        named.join(", ")
    )
}
