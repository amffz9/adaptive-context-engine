//! `ace refs`.

use super::Context;
use super::shared::{
    GREP_MAX_FILE_BYTES, PathFilter, SourceLines, envelope, hidden_suffix, insert_from, keeps,
    not_found_or_no_match, outside_in, required, resolve_from,
};
use crate::errors::{internal, store_error};
use crate::ranking::{self, RankOptions};
use ace_core::envelope::{CliError, Envelope, ErrorCode, Suggestion};
use ace_core::request::RefsRequest;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Whole-word occurrences of `name` in the indexed text files, leaving out the lines
/// in `definitions` (each one's first hit, its own name): `(occurrences, files)`. Backs "No references" with a text check.
fn word_occurrences(
    context: &Context,
    name: &str,
    definitions: &[(String, u32, u32)],
) -> Result<(usize, usize), CliError> {
    let matcher = regex::Regex::new(&format!(r"\b{}\b", regex::escape(name)))
        .map_err(|error| internal(format!("word pattern: {error}")))?;
    let (mut count, mut files) = (0, 0);
    for file in context.store.all_files().map_err(store_error)? {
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
        if !content.contains(name) {
            continue;
        }
        let mut hits: Vec<u32> = content
            .lines()
            .enumerate()
            .filter(|(_, line)| matcher.is_match(line))
            .map(|(index, _)| index as u32 + 1)
            .collect();
        // Each definition names itself once: its first hit is not a use.
        for (_, start, end) in definitions
            .iter()
            .filter(|(path, _, _)| *path == file.relative_path)
        {
            if let Some(at) = hits.iter().position(|line| start <= line && line <= end) {
                hits.remove(at);
            }
        }
        if !hits.is_empty() {
            count += hits.len();
            files += 1;
        }
    }
    Ok((count, files))
}

const REFS_USAGE: &str =
    "Usage: ace refs <symbol> [--exact] [--all] [--from path] [--json] [--quiet]";

/// `refs a b c` runs `refs` once per name; `data.names` holds each name's data and
/// stats, or its not-found message, so one missing name does not fail the others.
pub(super) fn cmd_refs_many(
    context: &Context,
    request: &RefsRequest,
) -> Result<Envelope, CliError> {
    let first = required(&request.symbol, REFS_USAGE)?;
    let mut names = Vec::new();
    for name in std::iter::once(first).chain(request.more.iter().map(String::as_str)) {
        let single = RefsRequest {
            symbol: Some(name.to_string()),
            more: Vec::new(),
            ..request.clone()
        };
        match cmd_refs(context, &single) {
            Ok(envelope) => names.push(json!({
                "name": name,
                "data": envelope.data,
                "stats": envelope.stats,
            })),
            Err(error) if matches!(error.code, ErrorCode::NotFound | ErrorCode::NoMatch) => {
                names.push(json!({"name": name, "error": error.message}))
            }
            Err(error) => return Err(error),
        }
    }
    let count = names.len();
    Ok(envelope(
        context,
        "refs",
        json!({ "names": names }),
        Vec::new(),
        json!({ "names": count }),
    ))
}

/// `Owner::name` (or `Owner.name`) as its two identifiers.
fn qualified_parts(symbol: &str) -> Option<(&str, &str)> {
    let (owner, base) = symbol
        .rsplit_once("::")
        .or_else(|| symbol.rsplit_once('.'))?;
    let owner = owner.rsplit("::").next().unwrap_or(owner);
    let ident = |text: &str| {
        !text.is_empty()
            && text.chars().all(|c| c.is_alphanumeric() || c == '_')
            && !text.starts_with(|c: char| c.is_ascii_digit())
    };
    (ident(owner) && ident(base)).then_some((owner, base))
}

/// `R4`: what `keep_owner_members` left out: the count, the dropped member calls by receiver, and
/// how many it kept only because their receiver is named like the owner (a guess).
struct OwnerFilter {
    dropped: usize,
    receivers: Vec<(String, usize)>,
    guessed: usize,
    possible: Vec<ranking::RefEntry>,
    /// Kept because the receiver is declared with a type that names the owner.
    typed: usize,
    /// Dropped because the receiver is declared with another type.
    other_typed: usize,
}

/// `R4`: names a variable holding an `owner` is often given: `state_runtime`, `runtime`,
/// `stateRuntime`, `stateruntime` for `StateRuntime`.
fn owner_variable_names(owner: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    for c in owner.chars() {
        if c.is_uppercase() && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
        current.extend(c.to_lowercase());
    }
    if !current.is_empty() {
        words.push(current);
    }
    let mut names = vec![words.join("_"), owner.to_lowercase()];
    if let Some(last) = words.last().filter(|_| words.len() > 1) {
        names.push(last.clone());
    }
    names.sort();
    names.dedup();
    names
}

/// The receiver of a member access whose text before the name is `before`: the identifier before
/// the `.`/`->` (`pool` in `self.pool.close()`), else `name()` for a call result, else `(expr)`.
/// A call that starts its line (`    .close()`) takes its receiver from the end of `previous`.
fn receiver_of(before: &str, previous: Option<&str>) -> Option<String> {
    let head = before
        .strip_suffix('.')
        .or_else(|| before.strip_suffix("->"))
        .or_else(|| before.strip_suffix("?."))?;
    let mut head = head.trim_end().trim_end_matches('?').to_string();
    if head.trim().is_empty() {
        head = previous?.trim_end().trim_end_matches('?').to_string();
    }
    let ident = |text: &str| -> String {
        let tail: Vec<char> = text
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        tail.into_iter().rev().collect()
    };
    let name = ident(&head);
    if !name.is_empty() {
        return Some(name);
    }
    if let Some(open) = head.strip_suffix(')').and_then(|rest| rest.rfind('(')) {
        let called = ident(&head[..open]);
        if !called.is_empty() {
            return Some(format!("{called}()"));
        }
    }
    Some("(expr)".to_string())
}

/// Keep the definitions of `base` whose parent is `owner`, and the references that
/// name `owner` before `base` (`Owner::base`, `Owner.base`), call it on `self`/`Self`/`this` inside
/// `owner`'s own blocks, or call it on a receiver named like `owner` (`runtime.close()` for
/// `StateRuntime::close`; counted in `guessed`).
#[expect(
    clippy::too_many_lines,
    reason = "written before the 100-line limit reached this branch; split it when it is next changed"
)]
fn keep_owner_members(
    context: &Context,
    grouped: &mut ranking::Grouped,
    owner: &str,
    base: &str,
) -> Result<OwnerFilter, CliError> {
    let mut receivers: HashMap<String, usize> = HashMap::new();
    let owner_names = owner_variable_names(owner);
    let mut guessed = 0;
    let is_owner = |name: &str| {
        name.eq_ignore_ascii_case(owner)
            || name
                .rsplit("::")
                .next()
                .is_some_and(|last| last.eq_ignore_ascii_case(owner))
    };
    grouped.definitions.retain(|d| {
        d.symbol.parent.as_deref().is_some_and(is_owner)
            || d.symbol
                .name
                .eq_ignore_ascii_case(&format!("{owner}::{base}"))
    });
    let path_forms = [format!("{owner}::"), format!("{owner}.")];
    let self_forms = ["self.", "Self::", "this.", "this->", "self::"];
    let mut owner_ranges: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
    let mut lines = SourceLines::new(&context.root);
    let mut dropped = 0;
    // Whether a file names `owner` as a whole word: a receiver there is more likely an `owner`.
    let owner_word = regex::Regex::new(&format!(r"\b{}\b", regex::escape(owner)))
        .map_err(|error| internal(format!("owner pattern: {error}")))?;
    let mut names_owner: HashMap<String, bool> = HashMap::new();
    let mut possible = Vec::new();
    let mut symbol_ranges: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
    let (mut typed, mut other_typed) = (0, 0);
    for group in [
        &mut grouped.exports,
        &mut grouped.imports,
        &mut grouped.usages,
        &mut grouped.members,
    ] {
        let mut kept = Vec::new();
        for entry in group.drain(..) {
            // The text right before the reference: `Owner::` / `self.` and so on.
            let before = lines
                .raw(&entry.relative_path, entry.reference.line)
                .map(|text| {
                    let column = (entry.reference.column as usize).saturating_sub(1);
                    let cut = (0..=column.min(text.len()))
                        .rev()
                        .find(|index| text.is_char_boundary(*index))
                        .unwrap_or(0);
                    text[..cut].trim_end().to_string()
                })
                .unwrap_or_default();
            let named = path_forms
                .iter()
                .any(|form| before.ends_with(form.as_str()));
            let on_self = !named && self_forms.iter().any(|form| before.ends_with(form)) && {
                if !owner_ranges.contains_key(&entry.relative_path) {
                    let ranges = context
                        .store
                        .file_by_path(&entry.relative_path)
                        .map_err(store_error)?
                        .map(|index| {
                            index
                                .symbols
                                .iter()
                                .filter(|s| {
                                    is_owner(&s.name) || s.parent.as_deref().is_some_and(is_owner)
                                })
                                .map(|s| (s.line_start, s.line_end))
                                .collect()
                        })
                        .unwrap_or_default();
                    owner_ranges.insert(entry.relative_path.clone(), ranges);
                }
                owner_ranges[&entry.relative_path]
                    .iter()
                    .any(|(start, end)| {
                        *start <= entry.reference.line && entry.reference.line <= *end
                    })
            };
            if named || on_self {
                kept.push(entry);
                continue;
            }
            let previous = if before.trim().ends_with('.') && before.trim().len() <= 2 {
                (1..=3)
                    .filter_map(|back| {
                        entry
                            .reference
                            .line
                            .checked_sub(back)
                            .filter(|line| *line > 0)
                            .and_then(|line| lines.raw(&entry.relative_path, line))
                    })
                    .find(|text| !text.trim().is_empty())
            } else {
                None
            };
            let receiver = receiver_of(&before, previous.as_deref());
            let in_owner_file = *names_owner
                .entry(entry.relative_path.clone())
                .or_insert_with(|| {
                    std::fs::read(context.root.join(&entry.relative_path))
                        .map(|bytes| owner_word.is_match(&String::from_utf8_lossy(&bytes)))
                        .unwrap_or(false)
                });
            // The receiver's declared type, when the text above the call says it.
            let declared = receiver
                .as_deref()
                .filter(|name| {
                    *name != "self"
                        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                        && !name.is_empty()
                })
                .and_then(|name| {
                    let start = enclosing_start(
                        context,
                        &mut symbol_ranges,
                        &entry.relative_path,
                        entry.reference.line,
                    );
                    // `obj.name.method()`: `name` is a field, declared somewhere in the file.
                    let field = before.ends_with(&format!(".{name}."))
                        || before.ends_with(&format!(".{name}?."));
                    declared_type(
                        &mut lines,
                        &entry.relative_path,
                        start,
                        entry.reference.line,
                        name,
                        field,
                    )
                });
            // `Self` and one-letter generics say nothing about the owner.
            let declared = declared.filter(|text| {
                let bare = text.trim_start_matches('&').trim();
                !(bare == "Self"
                    || bare.starts_with("Self ")
                    || bare.len() == 1
                    || text
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|w| w == "Self"))
            });
            if let Some(declared) = declared {
                if owner_word.is_match(&declared) {
                    typed += 1;
                    kept.push(entry);
                } else {
                    dropped += 1;
                    other_typed += 1;
                }
                continue;
            }
            let named_like_owner = receiver.as_deref().is_some_and(|name| {
                let name = name.strip_suffix("()").unwrap_or(name);
                owner_names
                    .iter()
                    .any(|owned| name.eq_ignore_ascii_case(owned))
            });
            if named_like_owner && in_owner_file {
                guessed += 1;
                kept.push(entry);
                continue;
            }
            // Only calls (`x.name(`, `x.name::<T>(`) are possible calls; `x.name` is a field.
            let called = lines
                .raw(&entry.relative_path, entry.reference.line)
                .is_some_and(|text| {
                    let start = (entry.reference.column as usize).saturating_sub(1) + base.len();
                    text.get(start..).is_some_and(|rest| {
                        let rest = rest.trim_start();
                        rest.starts_with('(') || rest.starts_with("::<")
                    })
                });
            if called && (named_like_owner || (in_owner_file && receiver.is_some())) {
                possible.push(entry);
                continue;
            }
            dropped += 1;
            if let Some(receiver) = receiver.filter(|_| called) {
                *receivers.entry(receiver).or_default() += 1;
            }
        }
        *group = kept;
    }
    let mut receivers: Vec<(String, usize)> = receivers.into_iter().collect();
    receivers.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    // The owner's own files first, then by path and line.
    let owner_files: Vec<String> = grouped
        .definitions
        .iter()
        .map(|d| d.relative_path.clone())
        .collect();
    possible.sort_by(|a, b| {
        (!owner_files.contains(&a.relative_path))
            .cmp(&!owner_files.contains(&b.relative_path))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
            .then_with(|| a.reference.line.cmp(&b.reference.line))
    });
    Ok(OwnerFilter {
        dropped,
        receivers,
        guessed,
        possible,
        typed,
        other_typed,
    })
}

/// `R4`: the first line of the innermost indexed symbol around `line` in `path` (1 when none).
fn enclosing_start(
    context: &Context,
    cache: &mut HashMap<String, Vec<(u32, u32)>>,
    path: &str,
    line: u32,
) -> u32 {
    let ranges = cache.entry(path.to_string()).or_insert_with(|| {
        context
            .store
            .file_by_path(path)
            .ok()
            .flatten()
            .map(|index| {
                index
                    .symbols
                    .iter()
                    .map(|s| (s.line_start, s.line_end))
                    .collect()
            })
            .unwrap_or_default()
    });
    ranges
        .iter()
        .filter(|(start, end)| *start <= line && line <= *end)
        .map(|(start, _)| *start)
        .max()
        .unwrap_or(1)
}

/// The type text at the start of `text`, cut at the first `,`, `)`, `=`, `;` or `{` outside `<>`
/// / `()` / `[]`; `None` unless it looks like a type (`&`, `mut`, `impl`, `dyn` or a capital).
fn type_text(text: &str) -> Option<String> {
    let mut depth = 0i32;
    let mut end = text.len();
    for (index, c) in text.char_indices() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ']' => depth -= 1,
            ')' if depth == 0 => {
                end = index;
                break;
            }
            ')' => depth -= 1,
            ',' | '=' | ';' | '{' if depth <= 0 => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    let found = text[..end].trim();
    let mut bare = found.trim_start_matches('&').trim_start();
    // A lifetime (`&'a T`).
    if let Some(rest) = bare.strip_prefix('\'') {
        bare = rest
            .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
            .trim_start();
    }
    let bare = bare.strip_prefix("mut ").unwrap_or(bare).trim_start();
    let typed = bare.starts_with("impl ")
        || bare.starts_with("dyn ")
        || bare.chars().next().is_some_and(char::is_uppercase);
    typed.then(|| found.to_string())
}

/// `R4`: the declared type of `receiver` at `line` in `path`: the closest `receiver: Type`
/// (parameter or annotated `let`) or `let receiver = Type::…` / `Type {` / `Type(` from `line` up
/// to `start`; for a `self.receiver` field, a `receiver: Type` field line anywhere in the file.
fn declared_type(
    lines: &mut SourceLines,
    path: &str,
    start: u32,
    line: u32,
    receiver: &str,
    field: bool,
) -> Option<String> {
    let name = regex::escape(receiver);
    let annotated =
        regex::Regex::new(&format!(r"(?:^|[^\w.])(?:mut\s+)?{name}\s*:\s*(.+)")).ok()?;
    // A value built from a type (`Owner::new(..)`, `Arc::new(Owner::new(..))`, `Owner { .. }`): the
    // whole value up to `;` stands for the type, so a wrapper around the owner still names it.
    let built = regex::Regex::new(&format!(
        r"\blet\s+(?:mut\s+)?{name}\s*=\s*(&?(?:[a-z_][\w]*::)*[A-Z]\w*\s*(?:::|\{{|\().*)"
    ))
    .ok()?;
    let dangling = regex::Regex::new(&format!(r"\blet\s+(?:mut\s+)?{name}\s*=\s*$")).ok()?;
    let value_type =
        regex::Regex::new(r"^\s*(&?(?:[a-z_][\w]*::)*[A-Z]\w*\s*(?:::|\{|\().*)").ok()?;
    let until_end = |text: &str| text.split(';').next().unwrap_or(text).trim().to_string();
    let lowest = start.max(line.saturating_sub(400)).max(1);
    for number in (lowest..=line).rev() {
        let Some(text) = lines.raw(path, number) else {
            continue;
        };
        if let Some(found) = annotated
            .captures(&text)
            .and_then(|caps| type_text(&caps[1]))
        {
            return Some(found);
        }
        if let Some(caps) = built.captures(&text) {
            return Some(until_end(&caps[1]));
        }
        // `let name =` with the value on the next line.
        if dangling.is_match(&text)
            && let Some(caps) = lines
                .raw(path, number + 1)
                .and_then(|next| value_type.captures(&next).map(|caps| until_end(&caps[1])))
        {
            return Some(caps);
        }
    }
    if field {
        let field_line =
            regex::Regex::new(&format!(r"^\s*(?:pub(?:\([^)]*\))?\s+)?{name}\s*:\s*(.+)")).ok()?;
        for number in 1..=20_000 {
            let text = lines.raw(path, number)?;
            if let Some(found) = field_line
                .captures(&text)
                .and_then(|caps| type_text(&caps[1]))
            {
                return Some(found);
            }
        }
    }
    None
}

#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
pub(super) fn cmd_refs(context: &Context, request: &RefsRequest) -> Result<Envelope, CliError> {
    let symbol = required(&request.symbol, REFS_USAGE)?;
    let exact = request.exact;
    let from = resolve_from(&context.root, request.from.as_deref());
    let mut candidates = context
        .store
        .reference_candidates(symbol, exact)
        .map_err(store_error)?;
    // `R4`: nothing is named `Owner::name` (the C++ out-of-line form), so look up `name` and keep
    // what belongs to `Owner`.
    let mut owner_target = None;
    if candidates.symbols.is_empty()
        && candidates.references.is_empty()
        && let Some((owner, base)) = qualified_parts(symbol)
    {
        candidates = context
            .store
            .reference_candidates(base, true)
            .map_err(store_error)?;
        owner_target = Some((owner, base));
    }
    let ranked_name = owner_target.map_or(symbol, |(_, base)| base);
    let symbols: Vec<(String, ace_core::SymbolInfo)> = candidates
        .symbols
        .into_iter()
        .map(|hit| (hit.relative_path, hit.symbol))
        .collect();
    let references: Vec<(i64, String, ace_core::ReferenceInfo)> = candidates
        .references
        .into_iter()
        .map(|hit| (hit.row_id, hit.relative_path, hit.reference))
        .collect();
    let options = RankOptions {
        exact,
        kinds: Vec::new(),
        from: from.clone(),
        max: usize::MAX,
    };
    let mut grouped = ranking::rank_references(&symbols, &references, ranked_name, &options);
    let mut unattributed = 0;
    let mut receivers = Vec::new();
    let mut guessed = 0;
    let mut possible = Vec::new();
    let (mut typed, mut other_typed) = (0, 0);
    if let Some((owner, base)) = owner_target {
        let filter = keep_owner_members(context, &mut grouped, owner, base)?;
        (unattributed, receivers, guessed, possible) = (
            filter.dropped,
            filter.receivers,
            filter.guessed,
            filter.possible,
        );
        (typed, other_typed) = (filter.typed, filter.other_typed);
    }
    let symbol_for_trim = ranked_name;
    let within = PathFilter::new(&request.within)?;
    let mut hidden = 0;
    if within.is_some() {
        let mut outside = grouped.clone();
        if !exact && !request.all {
            ranking::trim_references_to_exact(&mut outside, symbol_for_trim);
        }
        hidden = outside
            .definitions
            .iter()
            .filter(|d| !keeps(&within, &d.relative_path))
            .count()
            + [
                &outside.exports,
                &outside.imports,
                &outside.usages,
                &outside.members,
            ]
            .iter()
            .flat_map(|group| group.iter())
            .filter(|entry| !keeps(&within, &entry.relative_path))
            .count()
            + possible
                .iter()
                .filter(|entry| !keeps(&within, &entry.relative_path))
                .count();
        possible.retain(|entry| keeps(&within, &entry.relative_path));
        grouped
            .definitions
            .retain(|d| keeps(&within, &d.relative_path));
        for group in [
            &mut grouped.exports,
            &mut grouped.imports,
            &mut grouped.usages,
            &mut grouped.members,
        ] {
            group.retain(|entry| keeps(&within, &entry.relative_path));
        }
    }
    let trimmed = if !exact && !request.all {
        ranking::trim_references_to_exact(&mut grouped, symbol_for_trim)
    } else {
        0
    };
    let total = grouped.definitions.len()
        + grouped.exports.len()
        + grouped.imports.len()
        + grouped.usages.len()
        + grouped.members.len()
        + possible.len();
    if total == 0 {
        return Err(not_found_or_no_match(
            exact,
            format!(
                "No definitions or references found for \"{symbol}\"{}.",
                hidden_suffix(hidden)
            ),
        ));
    }
    // Only definitions matched and nothing was filtered away: check the name as text too.
    let text_check = if owner_target.is_none()
        && hidden == 0
        && !grouped.definitions.is_empty()
        && grouped.exports.is_empty()
        && grouped.imports.is_empty()
        && grouped.usages.is_empty()
        && grouped.members.is_empty()
    {
        let ranges: Vec<(String, u32, u32)> = grouped
            .definitions
            .iter()
            .map(|d| {
                (
                    d.relative_path.clone(),
                    d.symbol.line_start,
                    d.symbol.line_end,
                )
            })
            .collect();
        Some(word_occurrences(context, ranked_name, &ranges)?)
    } else {
        None
    };
    // Each reference carries its source line, so callers read as they would in grep output.
    let mut lines = SourceLines::new(&context.root);
    let mut entries = |group: &[ranking::RefEntry]| -> Value {
        Value::Array(
            group
                .iter()
                .map(|entry| {
                    let mut map = Map::new();
                    map.insert("file".into(), Value::String(entry.relative_path.clone()));
                    map.insert("line".into(), json!(entry.reference.line));
                    map.insert("column".into(), json!(entry.reference.column));
                    map.insert(
                        "kind".into(),
                        serde_json::to_value(entry.reference.kind).unwrap_or(Value::Null),
                    );
                    map.insert("name".into(), Value::String(entry.reference.name.clone()));
                    if let Some(source) = &entry.reference.source {
                        map.insert("source".into(), Value::String(source.clone()));
                    }
                    if let Some(context_symbol) = &entry.reference.context_symbol {
                        map.insert(
                            "contextSymbol".into(),
                            Value::String(context_symbol.clone()),
                        );
                    }
                    map.insert("score".into(), json!(entry.score));
                    if let Some(text) = lines.line(&entry.relative_path, entry.reference.line) {
                        map.insert("text".into(), Value::String(text));
                    }
                    Value::Object(map)
                })
                .collect(),
        )
    };
    let definitions: Vec<Value> = grouped
        .definitions
        .iter()
        .map(|entry| {
            json!({
                "file": entry.relative_path,
                "lineStart": entry.symbol.line_start,
                "lineEnd": entry.symbol.line_end,
                "kind": entry.symbol.kind.as_str(),
                "name": entry.symbol.name,
                "signature": entry.symbol.signature,
                "exported": entry.symbol.exported,
            })
        })
        .collect();
    let mut data = Map::new();
    data.insert("symbol".into(), Value::String(symbol.to_string()));
    data.insert("exact".into(), Value::Bool(exact));
    insert_from(&mut data, &from);
    data.insert(
        "matchSemantics".into(),
        json!({
            "kind": "name-based-candidates",
            "bindingResolution": false,
            "caseSensitive": false,
            "qualifiedNameMatching": "full-or-last-segment",
        }),
    );
    data.insert("definitions".into(), Value::Array(definitions));
    data.insert("exports".into(), entries(&grouped.exports));
    data.insert("imports".into(), entries(&grouped.imports));
    data.insert("usages".into(), entries(&grouped.usages));
    data.insert("members".into(), entries(&grouped.members));
    if !possible.is_empty() {
        data.insert("possible".into(), entries(&possible));
    }
    let suggestions = grouped
        .definitions
        .iter()
        .take(3)
        .map(|entry| Suggestion {
            label: format!("inspect {}", entry.symbol.name),
            command: format!(
                "ace inspect {} --symbol {}",
                entry.relative_path, entry.symbol.name
            ),
        })
        .collect();
    Ok(envelope(
        context,
        "refs",
        Value::Object(data),
        suggestions,
        {
            let mut stats = if trimmed > 0 {
                json!({"resultCount": total, "trimmed": trimmed})
            } else {
                json!({"resultCount": total})
            };
            outside_in(&mut stats, hidden);
            if let Some((count, files)) = text_check {
                stats["textOccurrences"] = json!(count);
                stats["textFiles"] = json!(files);
            }
            if let Some((owner, base)) = owner_target {
                stats["owner"] = json!(owner);
                stats["memberName"] = json!(base);
                if unattributed > 0 {
                    stats["unattributed"] = json!(unattributed);
                }
                if typed > 0 {
                    stats["receiverTyped"] = json!(typed);
                }
                if other_typed > 0 {
                    stats["otherTyped"] = json!(other_typed);
                }
                if guessed > 0 {
                    stats["receiverGuessed"] = json!(guessed);
                    stats["receiverNames"] = json!(owner_variable_names(owner));
                }
                if !receivers.is_empty() {
                    stats["receivers"] = Value::Array(
                        receivers
                            .iter()
                            .map(|(name, count)| json!({"receiver": name, "count": count}))
                            .collect(),
                    );
                }
            }
            stats
        },
    ))
}
