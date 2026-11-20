//! `ace grep`.

use super::Context;
use super::shared::{
    GREP_MAX_FILE_BYTES, PathFilter, envelope, hidden_suffix, insert_from, insert_within, keeps,
    not_found_or_no_match, outside_in, parse_max, required, resolve_from,
};
use crate::errors::{store_error, usage};
use ace_core::envelope::{CliError, Envelope};
use ace_core::text::js_trim;
use serde_json::{Map, Value, json};

const GREP_USAGE: &str = "Usage: ace grep <text> [--regex] [--ignore-case] [-C N | -A N | -B N] [--max N] [--from path] [--json] [--quiet]";

/// Longest line `grep` shows, in characters.
const GREP_TEXT_CHARS: usize = 200;

/// Most context lines `grep` shows on either side of a match, so `-C` cannot become a whole-file
/// read.
const GREP_CONTEXT_MAX: usize = 10;

/// A `-C`, `-A` or `-B` count: absent is `None`; otherwise the trimmed value must be all ASCII
/// digits, and is capped at [`GREP_CONTEXT_MAX`].
fn parse_context(raw: Option<&str>, flag: &str) -> Result<Option<usize>, CliError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = js_trim(raw);
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        let count = text.parse().unwrap_or(usize::MAX);
        return Ok(Some(count.min(GREP_CONTEXT_MAX)));
    }
    Err(usage(format!(
        "Invalid {flag} value: {raw} (a number of lines, at most {GREP_CONTEXT_MAX})"
    )))
}

/// A line as `grep` shows it: runs of blanks squeezed to one space, cut to [`GREP_TEXT_CHARS`]
/// with `…`.
fn grep_text(raw: &str) -> String {
    let squeezed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if squeezed.chars().count() > GREP_TEXT_CHARS {
        let cut: String = squeezed.chars().take(GREP_TEXT_CHARS).collect();
        format!("{}…", cut.trim_end())
    } else {
        squeezed
    }
}

/// Every line of the indexed files that holds the text (or matches `--regex`), in
/// path order (files under `--from` first), each with its innermost enclosing symbol from the
/// index, so "where is this text, and in which function" is one call. `--max` (default 50) caps
/// the matching lines shown; `stats.total` and `stats.files` count all of them. `-B`/`-A` (or
/// `-C` for both) add up to that many lines before and after each match as `before` and `after`;
/// windows that would overlap are merged, so each line is shown once.
#[expect(
    clippy::too_many_lines,
    reason = "written before the 100-line limit reached this branch; split it when it is next changed"
)]
pub(super) fn cmd_grep(
    context: &Context,
    request: &ace_core::request::GrepRequest,
) -> Result<Envelope, CliError> {
    let text = required(&request.pattern, GREP_USAGE)?;
    let max = parse_max(request.max.as_deref(), 50)?;
    let around = parse_context(request.context.as_deref(), "--context")?;
    let before = parse_context(request.before.as_deref(), "--before-context")?
        .or(around)
        .unwrap_or(0) as u32;
    let after = parse_context(request.after.as_deref(), "--after-context")?
        .or(around)
        .unwrap_or(0) as u32;
    let from = resolve_from(&context.root, request.from.as_deref());
    let pattern = if request.regex {
        text.to_string()
    } else {
        regex::escape(text)
    };
    let matcher = regex::RegexBuilder::new(&pattern)
        .case_insensitive(request.ignore_case)
        .build()
        .map_err(|error| usage(format!("Invalid --regex pattern: {error}")))?;
    let mut files = context.store.all_files().map_err(store_error)?;
    let within = PathFilter::new(&request.within)?;
    let mut hidden = 0usize;
    let under_from = |path: &str| {
        from.as_deref().is_some_and(|from| {
            from.is_empty() || path == from || path.starts_with(&format!("{from}/"))
        })
    };
    files.sort_by(|a, b| {
        under_from(&b.relative_path)
            .cmp(&under_from(&a.relative_path))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });
    let mut results: Vec<Value> = Vec::new();
    let (mut total, mut matched_files) = (0usize, 0usize);
    for file in files {
        if file.size > GREP_MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(context.root.join(&file.relative_path)) else {
            continue;
        };
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let content = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = content.lines().collect();
        let hits: Vec<(u32, &str)> = lines
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, line)| matcher.is_match(line))
            .map(|(index, line)| (index as u32 + 1, line))
            .collect();
        if hits.is_empty() {
            continue;
        }
        if !keeps(&within, &file.relative_path) {
            hidden += hits.len();
            continue;
        }
        total += hits.len();
        matched_files += 1;
        if results.len() >= max {
            continue;
        }
        let symbols = context
            .store
            .file_by_path(&file.relative_path)
            .map_err(store_error)?
            .map(|index| index.symbols)
            .unwrap_or_default();
        // The last line shown in this file, so context windows never repeat a line.
        let mut shown_to = 0u32;
        let context_lines = |range: std::ops::RangeInclusive<u32>| -> Value {
            Value::Array(
                range
                    .filter_map(|n| {
                        let text = lines.get((n as usize).checked_sub(1)?)?;
                        Some(json!({"line": n, "text": grep_text(text)}))
                    })
                    .collect(),
            )
        };
        let shown = max - results.len();
        for (position, &(line, raw)) in hits.iter().take(shown).enumerate() {
            let enclosing = symbols
                .iter()
                .filter(|s| s.line_start <= line && line <= s.line_end)
                .min_by_key(|s| (s.line_end - s.line_start, std::cmp::Reverse(s.line_start)));
            let mut map = Map::new();
            map.insert("file".into(), Value::String(file.relative_path.clone()));
            map.insert("line".into(), json!(line));
            map.insert("text".into(), Value::String(grep_text(raw)));
            if before + after > 0 {
                let first = line.saturating_sub(before).max(shown_to + 1);
                // Up to the next match (shown or cut by --max), which is never a context line.
                let next = hits.get(position + 1).map_or(u32::MAX, |(n, _)| *n);
                let last = line.saturating_add(after).min(next - 1);
                map.insert("before".into(), context_lines(first..=line - 1));
                map.insert("after".into(), context_lines(line + 1..=last));
                shown_to = last.max(line);
            }
            if let Some(symbol) = enclosing {
                map.insert("symbol".into(), Value::String(symbol.name.clone()));
                map.insert(
                    "symbolKind".into(),
                    Value::String(symbol.kind.as_str().into()),
                );
                map.insert("symbolLine".into(), json!(symbol.line_start));
                map.insert("symbolEnd".into(), json!(symbol.line_end));
                // The definition itself, so its line needs no check.
                map.insert(
                    "symbolSignature".into(),
                    Value::String(symbol.signature.clone()),
                );
            }
            results.push(Value::Object(map));
        }
    }
    if results.is_empty() {
        return Err(not_found_or_no_match(
            false,
            format!(
                "No lines matching \"{text}\" found{}.",
                hidden_suffix(hidden)
            ),
        ));
    }
    let shown = results.len();
    let mut data = Map::new();
    data.insert("pattern".into(), Value::String(text.to_string()));
    data.insert("regex".into(), Value::Bool(request.regex));
    data.insert("ignoreCase".into(), Value::Bool(request.ignore_case));
    insert_from(&mut data, &from);
    insert_within(&mut data, &request.within);
    if before + after > 0 {
        data.insert("context".into(), json!({"before": before, "after": after}));
    }
    data.insert("results".into(), Value::Array(results));
    Ok(envelope(
        context,
        "grep",
        Value::Object(data),
        Vec::new(),
        {
            let mut stats = json!({"resultCount": shown, "total": total, "files": matched_files});
            outside_in(&mut stats, hidden);
            stats
        },
    ))
}
