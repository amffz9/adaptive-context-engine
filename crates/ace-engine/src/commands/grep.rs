//! `ace grep`.

use super::Context;
use super::shared::{
    GREP_MAX_FILE_BYTES, PathFilter, envelope, hidden_suffix, insert_from, insert_within, keeps,
    not_found_or_no_match, outside_in, parse_max, required, resolve_from,
};
use crate::errors::{store_error, usage};
use ace_core::SymbolInfo;
use ace_core::envelope::{CliError, Envelope};
use ace_core::request::GrepRequest;
use ace_core::text::js_trim;
use ace_store::FileStamp;
use serde_json::{Map, Value, json};

const GREP_USAGE: &str = "Usage: ace grep <text> [--regex] [--ignore-case] [-C N | -A N | -B N] [--count | --compact] [--max N] [--from path] [--json] [--quiet]";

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

/// What a result is: a matching line under its enclosing definition (the default), a matching
/// line alone (`--compact`), or a file and how many lines in it match (`--count`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Blocks,
    Compact,
    Count,
}

impl Mode {
    fn parse(request: &GrepRequest, has_context: bool) -> Result<Self, CliError> {
        match (request.count, request.compact) {
            (true, true) => Err(usage(
                "--count and --compact cannot be combined: --count prints only counts per file.",
            )),
            (true, false) if has_context => Err(usage(
                "--count prints no lines, so it takes no -C, -A or -B.",
            )),
            (true, false) => Ok(Mode::Count),
            (false, true) => Ok(Mode::Compact),
            (false, false) => Ok(Mode::Blocks),
        }
    }

    /// `data.mode`, absent for the default.
    fn name(self) -> Option<&'static str> {
        match self {
            Mode::Blocks => None,
            Mode::Compact => Some("compact"),
            Mode::Count => Some("count"),
        }
    }
}

/// The validated flags of one `grep`.
struct Settings {
    matcher: regex::Regex,
    max: usize,
    before: u32,
    after: u32,
    mode: Mode,
}

impl Settings {
    fn parse(request: &GrepRequest, text: &str) -> Result<Self, CliError> {
        let max = parse_max(request.max.as_deref(), 50)?;
        let around = parse_context(request.context.as_deref(), "--context")?;
        let before = parse_context(request.before.as_deref(), "--before-context")?.or(around);
        let after = parse_context(request.after.as_deref(), "--after-context")?.or(around);
        let mode = Mode::parse(request, before.is_some() || after.is_some())?;
        let pattern = if request.regex {
            text.to_string()
        } else {
            regex::escape(text)
        };
        let matcher = regex::RegexBuilder::new(&pattern)
            .case_insensitive(request.ignore_case)
            .build()
            .map_err(|error| usage(format!("Invalid --regex pattern: {error}")))?;
        Ok(Settings {
            matcher,
            max,
            // At most GREP_CONTEXT_MAX (10), so the value fits.
            before: before.unwrap_or(0) as u32,
            after: after.unwrap_or(0) as u32,
            mode,
        })
    }
}

/// The indexed files in the order `grep` reads them: those under `--from` first, then by path.
fn ordered_files(context: &Context, from: Option<&str>) -> Result<Vec<FileStamp>, CliError> {
    let mut files = context.store.all_files().map_err(store_error)?;
    let under_from = |path: &str| {
        from.is_some_and(|from| {
            from.is_empty() || path == from || path.starts_with(&format!("{from}/"))
        })
    };
    files.sort_by(|a, b| {
        under_from(&b.relative_path)
            .cmp(&under_from(&a.relative_path))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });
    Ok(files)
}

/// A file's text, unless it is too large, unreadable or binary.
fn readable_text(context: &Context, file: &FileStamp) -> Option<String> {
    if file.size > GREP_MAX_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(context.root.join(&file.relative_path)).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The matching lines of one file, shown in full: each line with its `before`/`after` context
/// (windows that would overlap are merged, so each line is shown once) and, unless `--compact`,
/// its innermost enclosing symbol.
struct FileHits<'a> {
    path: &'a str,
    lines: &'a [&'a str],
    /// `(line number, line)` of every match in the file.
    hits: &'a [(u32, &'a str)],
    symbols: &'a [SymbolInfo],
}

impl FileHits<'_> {
    fn context_lines(&self, range: std::ops::RangeInclusive<u32>) -> Value {
        Value::Array(
            range
                .filter_map(|n| {
                    let text = self.lines.get((n as usize).checked_sub(1)?)?;
                    Some(json!({"line": n, "text": grep_text(text)}))
                })
                .collect(),
        )
    }

    /// The first `shown` matches as results.
    fn results(&self, settings: &Settings, shown: usize) -> Vec<Value> {
        let (before, after) = (settings.before, settings.after);
        // The last line shown in this file, so context windows never repeat a line.
        let mut shown_to = 0u32;
        let mut results = Vec::new();
        for (position, &(line, raw)) in self.hits.iter().take(shown).enumerate() {
            let mut map = Map::new();
            map.insert("file".into(), Value::String(self.path.to_string()));
            map.insert("line".into(), json!(line));
            map.insert("text".into(), Value::String(grep_text(raw)));
            if before + after > 0 {
                let first = line.saturating_sub(before).max(shown_to + 1);
                // Up to the next match (shown or cut by --max), which is never a context line.
                let next = self.hits.get(position + 1).map_or(u32::MAX, |(n, _)| *n);
                let last = line.saturating_add(after).min(next - 1);
                map.insert("before".into(), self.context_lines(first..=line - 1));
                map.insert("after".into(), self.context_lines(line + 1..=last));
                shown_to = last.max(line);
            }
            let enclosing = self
                .symbols
                .iter()
                .filter(|s| s.line_start <= line && line <= s.line_end)
                .min_by_key(|s| (s.line_end - s.line_start, std::cmp::Reverse(s.line_start)));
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
        results
    }
}

/// What the scan of every file found.
#[derive(Default)]
struct Found {
    results: Vec<Value>,
    /// Matching lines (`--in` kept), and the files that hold them.
    total: usize,
    files: usize,
    /// Matching lines outside `--in`.
    hidden: usize,
}

/// Every line of the indexed files that holds the text (or matches `--regex`), in
/// path order (files under `--from` first), each with its innermost enclosing symbol from the
/// index, so "where is this text, and in which function" is one call. `--max` (default 50) caps
/// the matching lines shown; `stats.total` and `stats.files` count all of them. `-B`/`-A` (or
/// `-C` for both) add up to that many lines before and after each match as `before` and `after`;
/// windows that would overlap are merged, so each line is shown once. `--compact` leaves out the
/// enclosing symbol; `--count` gives one result per file, `{file, count}`, and `--max` caps the
/// files listed.
pub(super) fn cmd_grep(context: &Context, request: &GrepRequest) -> Result<Envelope, CliError> {
    let text = required(&request.pattern, GREP_USAGE)?;
    let settings = Settings::parse(request, text)?;
    let from = resolve_from(&context.root, request.from.as_deref());
    let within = PathFilter::new(&request.within)?;
    let mut found = Found::default();
    for file in ordered_files(context, from.as_deref())? {
        let Some(content) = readable_text(context, &file) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        let hits: Vec<(u32, &str)> = lines
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, line)| settings.matcher.is_match(line))
            .map(|(index, line)| (index as u32 + 1, line))
            .collect();
        if hits.is_empty() {
            continue;
        }
        if !keeps(&within, &file.relative_path) {
            found.hidden += hits.len();
            continue;
        }
        found.total += hits.len();
        found.files += 1;
        if found.results.len() >= settings.max {
            continue;
        }
        if settings.mode == Mode::Count {
            found
                .results
                .push(json!({"file": file.relative_path, "count": hits.len()}));
            continue;
        }
        let symbols = if settings.mode == Mode::Compact {
            Vec::new()
        } else {
            context
                .store
                .file_by_path(&file.relative_path)
                .map_err(store_error)?
                .map(|index| index.symbols)
                .unwrap_or_default()
        };
        let file_hits = FileHits {
            path: &file.relative_path,
            lines: &lines,
            hits: &hits,
            symbols: &symbols,
        };
        let shown = settings.max - found.results.len();
        found.results.extend(file_hits.results(&settings, shown));
    }
    if found.results.is_empty() {
        return Err(not_found_or_no_match(
            false,
            format!(
                "No lines matching \"{text}\" found{}.",
                hidden_suffix(found.hidden)
            ),
        ));
    }
    let shown = found.results.len();
    let mut data = Map::new();
    data.insert("pattern".into(), Value::String(text.to_string()));
    data.insert("regex".into(), Value::Bool(request.regex));
    data.insert("ignoreCase".into(), Value::Bool(request.ignore_case));
    insert_from(&mut data, &from);
    insert_within(&mut data, &request.within);
    if let Some(mode) = settings.mode.name() {
        data.insert("mode".into(), Value::String(mode.into()));
    }
    let (before, after) = (settings.before, settings.after);
    if before + after > 0 {
        data.insert("context".into(), json!({"before": before, "after": after}));
    }
    data.insert("results".into(), Value::Array(found.results));
    let mut stats = json!({"resultCount": shown, "total": found.total, "files": found.files});
    outside_in(&mut stats, found.hidden);
    Ok(envelope(
        context,
        "grep",
        Value::Object(data),
        Vec::new(),
        stats,
    ))
}
