//! Helpers used by several commands.

use super::Context;
use crate::errors::usage;
use crate::indexer::node_relative;
use crate::location::resolve_against;
use ace_core::SymbolKind;
use ace_core::envelope::{CliError, Envelope, ErrorCode, SCHEMA_VERSION, Suggestion};
use ace_core::text::js_trim;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;

pub(super) fn not_found_or_no_match(exact: bool, message: String) -> CliError {
    CliError::new(
        if exact {
            ErrorCode::NoMatch
        } else {
            ErrorCode::NotFound
        },
        message,
    )
}

pub(super) fn envelope(
    context: &Context,
    command: &str,
    data: Value,
    suggestions: Vec<Suggestion>,
    stats: Value,
) -> Envelope {
    Envelope {
        ok: true,
        command: command.to_string(),
        root: context.root.to_string_lossy().into_owned(),
        data,
        error: None,
        warnings: Vec::new(),
        suggestions,
        stats,
        schema_version: SCHEMA_VERSION,
    }
}

/// Validates the kind names the front end already split, trimmed
/// and lower-cased (`--kinds` is split on `,`; `--kind` is not).
pub(super) fn parse_kinds(names: &[String]) -> Result<Vec<SymbolKind>, CliError> {
    let mut kinds = Vec::new();
    for name in names {
        match SymbolKind::parse(name) {
            Some(kind) => kinds.push(kind),
            None => {
                let valid: Vec<&str> = SymbolKind::ALL.iter().map(|k| k.as_str()).collect();
                return Err(usage(format!(
                    "Invalid --kinds value: {name}. Valid kinds: {}",
                    valid.join(", ")
                )));
            }
        }
    }
    Ok(kinds)
}

/// `--max`: absent is `fallback` (20 for search and locate, 5 for query); otherwise the trimmed
/// value must be all ASCII digits and positive (`--max=`, `3x`, `+3` are usage errors).
pub(super) fn parse_max(raw: Option<&str>, fallback: usize) -> Result<usize, CliError> {
    let Some(raw) = raw else {
        return Ok(fallback);
    };
    let text = js_trim(raw);
    if !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && text.bytes().any(|byte| byte != b'0')
    {
        return Ok(text.parse().unwrap_or(usize::MAX));
    }
    Err(usage(format!("Invalid --max value: {raw}")))
}

/// `--in` values as one matcher over relative paths. A value without wildcards is a
/// path prefix (`crates/core`, `src/a.rs`); one without `/` also matches any path component
/// (`tests`). `*` matches within one segment, `**` across segments, `?` one character, as in
/// `rg -g` (`*.rs`, `crates/**/tests`). A path matches when any value does.
pub(super) struct PathFilter(Vec<regex::Regex>);

impl PathFilter {
    pub(super) fn new(values: &[String]) -> Result<Option<Self>, CliError> {
        if values.is_empty() {
            return Ok(None);
        }
        let mut out = Vec::new();
        for value in values {
            let mut v = value.trim().replace('\\', "/");
            while let Some(rest) = v.strip_prefix("./") {
                v = rest.to_string();
            }
            let v = v.trim_end_matches('/');
            let mut body = String::new();
            let mut chars = v.chars().peekable();
            while let Some(c) = chars.next() {
                match c {
                    '*' if chars.peek() == Some(&'*') => {
                        chars.next();
                        if chars.peek() == Some(&'/') {
                            chars.next();
                            body.push_str("(?:.*/)?");
                        } else {
                            body.push_str(".*");
                        }
                    }
                    '*' => body.push_str("[^/]*"),
                    '?' => body.push_str("[^/]"),
                    other => body.push_str(&regex::escape(&other.to_string())),
                }
            }
            let anchored = if v.contains('/') {
                format!("(?i)^{body}(?:/|$)")
            } else {
                format!("(?i)(?:^|/){body}(?:/|$)")
            };
            out.push(
                regex::Regex::new(&anchored)
                    .map_err(|error| usage(format!("Invalid --in pattern {value:?}: {error}")))?,
            );
        }
        Ok(Some(Self(out)))
    }

    fn keeps(&self, path: &str) -> bool {
        self.0.iter().any(|pattern| pattern.is_match(path))
    }
}

pub(super) fn keeps(filter: &Option<PathFilter>, path: &str) -> bool {
    filter.as_ref().is_none_or(|filter| filter.keeps(path))
}

/// How many matches `--in` hid, so a too-narrow filter is visible.
pub(super) fn outside_in(stats: &mut Value, hidden: usize) {
    if hidden > 0 {
        stats["outsideIn"] = json!(hidden);
    }
}

pub(super) fn hidden_suffix(hidden: usize) -> String {
    if hidden > 0 {
        format!(" under --in ({hidden} outside it)")
    } else {
        String::new()
    }
}

pub(super) fn insert_within(map: &mut Map<String, Value>, within: &[String]) {
    if !within.is_empty() {
        map.insert("in".into(), json!(within));
    }
}

/// The `--from` path resolved against `root` and made relative to it; absent when empty.
pub(super) fn resolve_from(root: &Path, from: Option<&str>) -> Option<String> {
    let from = from.filter(|text| !text.is_empty())?;
    Some(node_relative(root, &resolve_against(root, from)))
}

pub(super) fn insert_from(map: &mut Map<String, Value>, from: &Option<String>) {
    if let Some(from) = from {
        map.insert("from".into(), Value::String(from.clone()));
    }
}

pub(super) fn required<'a>(value: &'a Option<String>, message: &str) -> Result<&'a str, CliError> {
    value
        .as_deref()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| usage(message))
}

/// `stats.more`, the results `--max` left out, when there are any.
pub(super) fn insert_more(stats: &mut Value, more: usize) {
    if more > 0 {
        stats["more"] = json!(more);
    }
}

/// Files `grep` skips: larger than this, or with a NUL byte in their first 8 KiB.
pub(super) const GREP_MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Longest source line `refs` shows for a reference, in characters.
const REFS_TEXT_CHARS: usize = 160;

/// Source lines of the files `refs` reports, read once per file.
pub(super) struct SourceLines<'a> {
    root: &'a Path,
    files: HashMap<String, Option<Vec<String>>>,
}

impl<'a> SourceLines<'a> {
    pub(super) fn new(root: &'a Path) -> Self {
        Self {
            root,
            files: HashMap::new(),
        }
    }

    /// The 1-based `line` of `relative_path` as written (owner filtering reads the text before
    /// a reference's column).
    pub(super) fn raw(&mut self, relative_path: &str, line: u32) -> Option<String> {
        let root = self.root;
        self.files
            .entry(relative_path.to_string())
            .or_insert_with(|| {
                let bytes = std::fs::read(root.join(relative_path)).ok()?;
                Some(
                    String::from_utf8_lossy(&bytes)
                        .lines()
                        .map(str::to_string)
                        .collect(),
                )
            })
            .as_ref()?
            .get((line as usize).checked_sub(1)?)
            .cloned()
    }

    /// The 1-based `line` of `relative_path`, blanks squeezed and cut to [`REFS_TEXT_CHARS`] (with `…`),
    /// or `None` when the file cannot be read or is shorter.
    pub(super) fn line(&mut self, relative_path: &str, line: u32) -> Option<String> {
        let root = self.root;
        let lines = self
            .files
            .entry(relative_path.to_string())
            .or_insert_with(|| {
                let bytes = std::fs::read(root.join(relative_path)).ok()?;
                Some(
                    String::from_utf8_lossy(&bytes)
                        .lines()
                        .map(str::to_string)
                        .collect(),
                )
            });
        // Runs of blanks (tab-aligned arguments) read as one space.
        let text = lines
            .as_ref()?
            .get((line as usize).checked_sub(1)?)?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if text.chars().count() <= REFS_TEXT_CHARS {
            return Some(text);
        }
        let cut: String = text.chars().take(REFS_TEXT_CHARS).collect();
        Some(format!("{}…", cut.trim_end()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only all-digit positive values; `--max=` is an error, absent falls back.
    #[test]
    fn max_must_be_a_positive_integer() {
        let message = |raw: &str| parse_max(Some(raw), 20).err().map(|e| e.message);
        assert_eq!(parse_max(None, 20).ok(), Some(20));
        assert_eq!(parse_max(None, 5).ok(), Some(5));
        assert_eq!(parse_max(Some("5"), 20).ok(), Some(5));
        assert_eq!(parse_max(Some(" 7 "), 20).ok(), Some(7));
        assert_eq!(parse_max(Some("007"), 20).ok(), Some(7));
        assert_eq!(
            parse_max(Some("99999999999999999999999"), 20).ok(),
            Some(usize::MAX)
        );
        assert_eq!(message(""), Some("Invalid --max value: ".to_string()));
        assert_eq!(message("3x"), Some("Invalid --max value: 3x".to_string()));
        assert_eq!(message(" 7x"), Some("Invalid --max value:  7x".to_string()));
        assert_eq!(message("+3"), Some("Invalid --max value: +3".to_string()));
        assert_eq!(message("0"), Some("Invalid --max value: 0".to_string()));
        assert_eq!(message("-3"), Some("Invalid --max value: -3".to_string()));
        assert_eq!(message("abc"), Some("Invalid --max value: abc".to_string()));
    }

    #[test]
    fn kinds_split_trim_lower_and_validate() {
        let kinds = parse_kinds(&["class".into(), "method".into(), "enum".into()]).expect("valid");
        assert_eq!(
            kinds,
            vec![SymbolKind::Class, SymbolKind::Method, SymbolKind::Enum]
        );
        let error = parse_kinds(&["class,method".into()]).expect_err("--kind is not split");
        assert!(
            error
                .message
                .starts_with("Invalid --kinds value: class,method.")
        );
        let error = parse_kinds(&["bogus".into()]).expect_err("invalid");
        assert!(
            error
                .message
                .starts_with("Invalid --kinds value: bogus. Valid kinds: function, class")
        );
    }
}
