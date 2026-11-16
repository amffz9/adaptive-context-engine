//! Search, locate and references ranking. Pure over in-memory rows. Packet P6.
//! Contract: `plans/rust-port/contracts/ranking.md`; oracle: `src/index-store.ts:160-480,
//! 1508-1620, 1735-1900` and `src/relevance.ts`.
//!
//! All scores are integers. Case folding is full Unicode (`js_lower`), as JavaScript's
//! `toLowerCase`; the store's SQL prefilters fold ASCII only and are not this module's business.

use std::cmp::Ordering;
use std::collections::HashSet;

use ace_core::extensions::is_supported_extension;
use ace_core::relevance::{
    last_path_segment, last_qualified_segment, matching_words, normalize_path, normalize_text,
    path_prefix_similarity, required_semantic_hits, tokenize_text,
};
use ace_core::text::{compare_code_points, utf16_len};
use ace_core::{FileIndex, ReferenceInfo, ReferenceKind, SymbolInfo, SymbolKind};

const OWNER_MATCH_BONUS: i64 = 500;

/// A declaration-style query such as `class Asset` or `Component::Select`.
///
/// `kinds` is empty when the query had no declaration keyword (the oracle's `undefined`; a
/// keyword always yields at least one kind).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub kinds: Vec<SymbolKind>,
    pub name: String,
    pub owner: Option<String>,
}

/// Options shared by the three rankers. `max` only truncates `rank_symbols` and `rank_files`;
/// `rank_references` ignores it.
#[derive(Debug, Clone)]
pub struct RankOptions {
    pub exact: bool,
    /// `--kinds`; empty means no filter.
    pub kinds: Vec<SymbolKind>,
    pub from: Option<String>,
    pub max: usize,
}

impl Default for RankOptions {
    /// `max` is the command default of 20.
    fn default() -> Self {
        RankOptions {
            exact: false,
            kinds: Vec::new(),
            from: None,
            max: 20,
        }
    }
}

/// Score and reasons of one match. `name_match` is true when a name reason (`exact-name`,
/// `exact-qualified-segment`, `prefix-name`, `substring-name`) is present; always false for files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scored {
    pub score: i64,
    pub reasons: Vec<String>,
    pub name_match: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    pub relative_path: String,
    pub symbol: SymbolInfo,
    pub score: i64,
    pub reasons: Vec<String>,
    pub name_match: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocateResult {
    pub relative_path: String,
    pub score: i64,
    pub reasons: Vec<String>,
}

/// One reference row in a group.
#[derive(Debug, Clone, PartialEq)]
pub struct RefEntry {
    pub relative_path: String,
    pub reference: ReferenceInfo,
    pub score: i64,
}

/// One definition (the oracle computes no score for definitions).
#[derive(Debug, Clone, PartialEq)]
pub struct DefinitionEntry {
    pub relative_path: String,
    pub symbol: SymbolInfo,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Grouped {
    pub definitions: Vec<DefinitionEntry>,
    pub exports: Vec<RefEntry>,
    pub imports: Vec<RefEntry>,
    pub usages: Vec<RefEntry>,
    pub members: Vec<RefEntry>,
}

// ── Intent ────────────────────────────────────────────────────────

/// JavaScript `\s`.
fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

const DECLARATION_MODIFIERS: [&str; 10] = [
    "export",
    "default",
    "public",
    "private",
    "protected",
    "static",
    "abstract",
    "final",
    "async",
    "readonly",
];

/// `text.replace(/^(?:(?:export|default|...)\s+)+/i, "")`.
fn strip_declaration_modifiers(text: &str) -> &str {
    let mut rest = text;
    loop {
        let word_end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let word = &rest[..word_end];
        if word.is_empty()
            || !DECLARATION_MODIFIERS
                .iter()
                .any(|modifier| modifier.eq_ignore_ascii_case(word))
        {
            return rest;
        }
        let after = &rest[word_end..];
        let trimmed = after.trim_start_matches(is_js_ws);
        if trimmed.len() == after.len() {
            return rest;
        }
        rest = trimmed;
    }
}

fn declaration_keyword_kinds(word: &str) -> Option<Vec<SymbolKind>> {
    let kinds = match word.to_ascii_lowercase().as_str() {
        "class" => vec![SymbolKind::Class],
        "interface" => vec![SymbolKind::Interface],
        "trait" => vec![SymbolKind::Trait],
        "enum" => vec![SymbolKind::Enum],
        "struct" => vec![SymbolKind::Struct],
        "type" => vec![SymbolKind::Type],
        "namespace" => vec![SymbolKind::Namespace],
        "method" => vec![SymbolKind::Method],
        "function" | "func" | "def" | "fn" => vec![SymbolKind::Function, SymbolKind::Method],
        "const" => vec![SymbolKind::Constant, SymbolKind::Variable],
        _ => return None,
    };
    Some(kinds)
}

/// `/^([a-z]+)\s+(\S+)$/i` over `text`: the keyword word and the single word after it.
fn split_declaration(text: &str) -> Option<(&str, &str)> {
    let letters_end = text
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    if letters_end == 0 {
        return None;
    }
    let rest = &text[letters_end..];
    let name = rest.trim_start_matches(is_js_ws);
    if name.len() == rest.len() || name.is_empty() || name.contains(is_js_ws) {
        return None;
    }
    Some((&text[..letters_end], name))
}

/// `/^[A-Za-z_$][\w$]*$/`.
fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// `/^[A-Za-z_$\\][\w$\\:.>-]*$/`.
fn is_owner_path(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$' || c == '\\' => {}
        _ => return false,
    }
    chars
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '\\' | ':' | '.' | '>' | '-'))
}

/// `/^(.+)(?:::|->|\\|\.)([A-Za-z_$][\w$]*)$/`: greedy, so the split is at the last separator whose
/// remainder is an identifier. `.` does not match line terminators.
fn split_qualified(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    for i in (1..bytes.len()).rev() {
        let width = match bytes[i] {
            b':' if bytes.get(i + 1) == Some(&b':') => 2,
            b'-' if bytes.get(i + 1) == Some(&b'>') => 2,
            b'\\' | b'.' => 1,
            _ => continue,
        };
        if !text.is_char_boundary(i) {
            continue;
        }
        let (prefix, suffix) = (&text[..i], &text[i + width..]);
        if is_identifier(suffix) && !prefix.contains(is_js_line_terminator) {
            return Some((prefix, suffix));
        }
    }
    None
}

/// How agents type symbol lookups: a leading declaration keyword becomes a kind filter and a
/// qualifier becomes an owner (`parseSearchIntent`).
pub fn parse_search_intent(query: &str) -> Option<Intent> {
    let mut text = ace_core::text::js_trim(query);
    let mut kinds: Vec<SymbolKind> = Vec::new();
    if let Some((keyword, name)) = split_declaration(strip_declaration_modifiers(text))
        && let Some(found) = declaration_keyword_kinds(keyword)
    {
        kinds = found;
        text = name;
    }

    let mut owner: Option<String> = None;
    if let Some((prefix, name)) = split_qualified(text)
        && is_owner_path(prefix)
    {
        owner = Some(prefix.to_string());
        text = name;
    }

    if (kinds.is_empty() && owner.is_none()) || !is_identifier(text) {
        return None;
    }
    Some(Intent {
        kinds,
        name: text.to_string(),
        owner,
    })
}

// ── Symbol scoring ────────────────────────────────────────────────

fn matches_exact_name(name: &str, query: &str) -> bool {
    let lower_query = normalize_text(query);
    normalize_text(name) == lower_query
        || normalize_text(last_qualified_segment(name)) == lower_query
}

/// `ownerMatches`: the symbol's parent, or the qualifier of its own name (`Widget::draw`), ends in
/// the owner; or a parentless symbol sits in a file with a namespace symbol named as the owner.
fn owner_matches(file_symbols: &[SymbolInfo], symbol: &SymbolInfo, owner: &str) -> bool {
    let owner_name = normalize_text(last_qualified_segment(&owner.replace("->", "::")));
    let name = symbol.name.as_str();
    // `name.slice(0, name.length - last.length)`, in UTF-16 units.
    let keep = utf16_len(name).saturating_sub(utf16_len(last_qualified_segment(name)));
    let units: Vec<u16> = name.encode_utf16().take(keep).collect();
    let mut qualifier = String::from_utf16_lossy(&units);
    for separator in ["::", ".", "\\"] {
        if qualifier.ends_with(separator) {
            qualifier.truncate(qualifier.len() - separator.len());
            break;
        }
    }
    let parent = symbol.parent.as_deref().unwrap_or("");
    for candidate in [parent, qualifier.as_str()] {
        if !candidate.is_empty() && normalize_text(last_qualified_segment(candidate)) == owner_name
        {
            return true;
        }
    }
    parent.is_empty()
        && file_symbols.iter().any(|candidate| {
            candidate.kind == SymbolKind::Namespace
                && normalize_text(&candidate.name) == normalize_text(owner)
        })
}

/// The query-side values of `scoreSearchCandidate`, computed once per ranking pass.
struct SymbolQuery<'a> {
    query: &'a str,
    lower: String,
    tokens: Vec<String>,
    minimum_hits: usize,
    exact: bool,
    from: Option<&'a str>,
}

impl<'a> SymbolQuery<'a> {
    fn new(query: &'a str, options: &'a RankOptions) -> Self {
        let tokens = tokenize_text(query);
        let minimum_hits = required_semantic_hits(tokens.len()).max(tokens.len().min(2));
        SymbolQuery {
            query,
            lower: normalize_text(query),
            tokens,
            minimum_hits,
            exact: options.exact,
            from: options.from.as_deref(),
        }
    }

    /// `scoreSearchCandidate`; `path_hits` is `matching_words(tokens, relative_path)`.
    fn score(
        &self,
        relative_path: &str,
        path_hits: &[String],
        symbol: &SymbolInfo,
    ) -> Option<Scored> {
        let name = normalize_text(&symbol.name);
        let qualified = normalize_text(last_qualified_segment(&symbol.name));
        let mut reasons: Vec<&'static str> = Vec::new();
        let mut score: i64 = 0;
        let mut name_hit = false;

        if matches_exact_name(&symbol.name, self.query) {
            score += 1000;
            reasons.push(if name == self.lower {
                "exact-name"
            } else {
                "exact-qualified-segment"
            });
            name_hit = true;
        } else if self.exact {
            return None;
        } else if name.starts_with(&self.lower) || qualified.starts_with(&self.lower) {
            score += 900;
            reasons.push("prefix-name");
            name_hit = true;
        } else if name.contains(&self.lower) || qualified.contains(&self.lower) {
            score += 800;
            reasons.push("substring-name");
            name_hit = true;
        }

        let mut unique_hits: HashSet<&str> = HashSet::new();
        let signature_hits;
        let doc_hits;
        if !self.exact {
            signature_hits = matching_words(&self.tokens, &symbol.signature);
            doc_hits = matching_words(&self.tokens, symbol.doc_comment.as_deref().unwrap_or(""));

            if reasons.is_empty() && !signature_hits.is_empty() {
                score += 700 + 5 * signature_hits.len() as i64;
                reasons.push("signature-token");
            }
            if !doc_hits.is_empty() {
                score += 15 * doc_hits.len() as i64;
                reasons.push("doc-token");
            }
            if !path_hits.is_empty() {
                score += 10 * path_hits.len() as i64;
                reasons.push("path-token");
            }
            for token in signature_hits.iter().chain(&doc_hits).chain(path_hits) {
                unique_hits.insert(token.as_str());
            }
        }

        // Name-less matches need full coverage for short queries.
        if !name_hit && unique_hits.len() < self.minimum_hits {
            return None;
        }
        if reasons.is_empty() {
            return None;
        }

        if symbol.exported {
            score += 25;
            reasons.push("exported");
        }

        let path_bias = path_prefix_similarity(self.from, Some(relative_path));
        if path_bias > 0 {
            score += 20 * path_bias as i64;
            reasons.push("path-bias");
        }

        let mut unique_reasons: Vec<String> = Vec::with_capacity(reasons.len() + 1);
        for reason in reasons {
            if !unique_reasons.iter().any(|seen| seen == reason) {
                unique_reasons.push(reason.to_string());
            }
        }
        let name_match = unique_reasons.iter().any(|reason| is_name_reason(reason));
        Some(Scored {
            score,
            reasons: unique_reasons,
            name_match,
        })
    }
}

fn is_name_reason(reason: &str) -> bool {
    matches!(
        reason,
        "exact-name" | "exact-qualified-segment" | "prefix-name" | "substring-name"
    )
}

/// Scores one symbol against the query, or `None` when it is not a match. `file_symbols` are the
/// symbols of the same file (for the namespace owner rule); `owner` adds the +500 `owner` reason.
pub fn score_symbol(
    relative_path: &str,
    symbol: &SymbolInfo,
    file_symbols: &[SymbolInfo],
    query: &str,
    owner: Option<&str>,
    options: &RankOptions,
) -> Option<Scored> {
    let prepared = SymbolQuery::new(query, options);
    let path_hits = if options.exact {
        Vec::new()
    } else {
        matching_words(&prepared.tokens, relative_path)
    };
    score_with_owner(
        &prepared,
        relative_path,
        &path_hits,
        symbol,
        file_symbols,
        owner,
    )
}

fn score_with_owner(
    prepared: &SymbolQuery<'_>,
    relative_path: &str,
    path_hits: &[String],
    symbol: &SymbolInfo,
    file_symbols: &[SymbolInfo],
    owner: Option<&str>,
) -> Option<Scored> {
    let mut scored = prepared.score(relative_path, path_hits, symbol)?;
    if let Some(owner) = owner
        && owner_matches(file_symbols, symbol, owner)
    {
        scored.score += OWNER_MATCH_BONUS;
        scored.reasons.push("owner".to_string());
    }
    Some(scored)
}

/// One `rankSymbolCandidates` pass over `files`: kind filter, scoring, owner bonus, sort. Not
/// truncated.
fn rank_pass(
    files: &[FileIndex],
    query: &str,
    kinds: &[SymbolKind],
    owner: Option<&str>,
    options: &RankOptions,
) -> Vec<SearchResult> {
    let prepared = SymbolQuery::new(query, options);
    // (score, name length, file index, symbol index, scored)
    let mut hits: Vec<(i64, usize, usize, usize, Scored)> = Vec::new();
    for (file_index, file) in files.iter().enumerate() {
        let path_hits = if options.exact {
            Vec::new()
        } else {
            matching_words(&prepared.tokens, &file.relative_path)
        };
        for (symbol_index, symbol) in file.symbols.iter().enumerate() {
            if !kinds.is_empty() && !kinds.contains(&symbol.kind) {
                continue;
            }
            if let Some(scored) = score_with_owner(
                &prepared,
                &file.relative_path,
                &path_hits,
                symbol,
                &file.symbols,
                owner,
            ) {
                hits.push((
                    scored.score,
                    utf16_len(&symbol.name),
                    file_index,
                    symbol_index,
                    scored,
                ));
            }
        }
    }

    hits.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| compare_code_points(&files[a.2].relative_path, &files[b.2].relative_path))
            .then_with(|| {
                files[a.2].symbols[a.3]
                    .line_start
                    .cmp(&files[b.2].symbols[b.3].line_start)
            })
    });

    hits.into_iter()
        .map(
            |(score, _, file_index, symbol_index, scored)| SearchResult {
                relative_path: files[file_index].relative_path.clone(),
                symbol: files[file_index].symbols[symbol_index].clone(),
                score,
                reasons: scored.reasons,
                name_match: scored.name_match,
            },
        )
        .collect()
}

/// The kind filter and owner for the intent pass, or `None` when the pass is skipped
/// (`searchSymbolsDetailed`).
fn intent_pass_kinds(intent: &Intent, options: &RankOptions) -> Option<Vec<SymbolKind>> {
    let kinds: Vec<SymbolKind> = if !intent.kinds.is_empty() && !options.kinds.is_empty() {
        intent
            .kinds
            .iter()
            .copied()
            .filter(|kind| options.kinds.contains(kind))
            .collect()
    } else if !intent.kinds.is_empty() {
        intent.kinds.clone()
    } else {
        options.kinds.clone()
    };
    if intent.kinds.is_empty() || !kinds.is_empty() {
        Some(kinds)
    } else {
        None
    }
}

/// Ranks symbols for `search` when the candidate files depend on the query text: `load` is called
/// with the intent name for the intent pass and with the original query for the fallback pass, as
/// the oracle's candidate narrowing is per query. Sorted, truncated to `options.max`.
pub fn rank_symbols_with<E>(
    load: &mut dyn FnMut(&str) -> Result<Vec<FileIndex>, E>,
    query: &str,
    options: &RankOptions,
) -> Result<Vec<SearchResult>, E> {
    if let Some(intent) = parse_search_intent(query)
        && let Some(kinds) = intent_pass_kinds(&intent, options)
    {
        let files = load(&intent.name)?;
        let mut results = rank_pass(
            &files,
            &intent.name,
            &kinds,
            intent.owner.as_deref(),
            options,
        );
        if results.iter().any(|result| {
            result
                .reasons
                .iter()
                .any(|reason| reason.starts_with("exact-"))
        }) {
            results.truncate(options.max);
            return Ok(results);
        }
    }
    let files = load(query)?;
    let mut results = rank_pass(&files, query, &options.kinds, None, options);
    results.truncate(options.max);
    Ok(results)
}

/// Deviation `S1`: how far below the top score a result may be and still follow an exact-name hit.
///
/// Chosen from the agent trial (`bench/agent-trial`, 97 tasks): among exact-name hits the scores
/// differ by at most 45 (`exported` 25, path bias 20 per shared directory), while the nearest
/// non-exact results score 95 or more below (`prefix-name` is 900 against 1000), so 50 keeps
/// every exact variant and drops all token-only, substring and prefix matches. `--all` shows them.
pub const EXACT_MARGIN: i64 = 50;

/// Whether a result matched the query's whole name (`--exact`'s notion: the name, or the last
/// segment of a qualified name, equal to the query ignoring case).
fn is_exact_result(result: &SearchResult) -> bool {
    result
        .reasons
        .iter()
        .any(|reason| reason == "exact-name" || reason == "exact-qualified-segment")
}

/// Deviation `S1`: when some result matches the query's full name exactly, keeps those and the
/// results scoring within [`EXACT_MARGIN`] of the top score; returns how many were dropped.
/// `results` must be sorted (best first) and not yet truncated. Without an exact result nothing
/// changes.
pub fn trim_to_exact_matches(results: &mut Vec<SearchResult>) -> usize {
    let Some(top) = results.first().map(|result| result.score) else {
        return 0;
    };
    if !results.iter().any(is_exact_result) {
        return 0;
    }
    let before = results.len();
    results.retain(|result| is_exact_result(result) || top - result.score <= EXACT_MARGIN);
    before - results.len()
}

/// Ranks candidate files' symbols; sorted, truncated to `options.max`. Both passes use the same
/// `files` (see [`rank_symbols_with`] when the candidates differ per query).
pub fn rank_symbols(files: &[FileIndex], query: &str, options: &RankOptions) -> Vec<SearchResult> {
    let loaded: Result<Vec<SearchResult>, std::convert::Infallible> =
        rank_symbols_with(&mut |_| Ok(files.to_vec()), query, options);
    match loaded {
        Ok(results) => results,
        Err(never) => match never {},
    }
}

// ── File scoring (locate) ─────────────────────────────────────────

/// `pathQueryTokens`: tokens of the query, with supported-extension tokens removed when there is
/// more than one token and something remains.
pub fn path_query_tokens(query: &str) -> Vec<String> {
    let tokens = tokenize_text(query);
    if tokens.len() <= 1 {
        return tokens;
    }
    let filtered: Vec<String> = tokens
        .iter()
        .filter(|token| !is_supported_extension(token))
        .cloned()
        .collect();
    if filtered.is_empty() {
        tokens
    } else {
        filtered
    }
}

struct FileQuery<'a> {
    lower: String,
    tokens: Vec<String>,
    exact: bool,
    from: Option<&'a str>,
}

impl<'a> FileQuery<'a> {
    fn new(query: &str, options: &'a RankOptions) -> Self {
        FileQuery {
            lower: normalize_path(query),
            tokens: path_query_tokens(query),
            exact: options.exact,
            from: options.from.as_deref(),
        }
    }

    /// `scoreFileCandidate`.
    fn score(&self, relative_path: &str) -> Option<Scored> {
        let path = normalize_path(relative_path);
        let base = last_path_segment(relative_path);
        let mut reasons: Vec<&'static str> = Vec::new();
        let mut score: i64 = 0;

        if path == self.lower {
            score += 1200;
            reasons.push("exact-path");
        } else if base == self.lower {
            score += 1000;
            reasons.push("exact-basename");
        } else if self.exact {
            return None;
        } else {
            if path.starts_with(&self.lower) {
                score += 900;
                reasons.push("prefix-path");
            } else if base.starts_with(&self.lower) {
                score += 850;
                reasons.push("prefix-basename");
            } else if base.contains(&self.lower) {
                score += 775;
                reasons.push("substring-basename");
            } else if path.contains(&self.lower) {
                score += 700;
                reasons.push("substring-path");
            }

            let basename_hits = self
                .tokens
                .iter()
                .filter(|t| base.contains(t.as_str()))
                .count();
            let segment_hits = self
                .tokens
                .iter()
                .filter(|token| {
                    path.split('/')
                        .filter(|segment| !segment.is_empty())
                        .any(|segment| segment.contains(token.as_str()))
                })
                .count();
            let path_hits = self
                .tokens
                .iter()
                .filter(|t| path.contains(t.as_str()))
                .count();

            if basename_hits > 0 {
                score += 80 * basename_hits as i64;
                reasons.push("basename-token");
            }
            if segment_hits > 0 {
                score += 40 * segment_hits as i64;
                reasons.push("segment-token");
            }
            if path_hits > 0 {
                score += 15 * path_hits as i64;
                reasons.push("path-token");
            }
        }

        if reasons.is_empty() {
            return None;
        }

        let path_bias = path_prefix_similarity(self.from, Some(relative_path));
        if path_bias > 0 {
            score += 25 * path_bias as i64;
            reasons.push("path-bias");
        }

        let mut unique_reasons: Vec<String> = Vec::with_capacity(reasons.len());
        for reason in reasons {
            if !unique_reasons.iter().any(|seen| seen == reason) {
                unique_reasons.push(reason.to_string());
            }
        }
        Some(Scored {
            score,
            reasons: unique_reasons,
            name_match: false,
        })
    }
}

/// Scores one path for `locate`.
pub fn score_file(path: &str, query: &str, options: &RankOptions) -> Option<Scored> {
    FileQuery::new(query, options).score(path)
}

fn score_paths(paths: &[String], prepared: &FileQuery<'_>) -> Vec<LocateResult> {
    paths
        .iter()
        .filter_map(|path| {
            prepared.score(path).map(|scored| LocateResult {
                relative_path: path.clone(),
                score: scored.score,
                reasons: scored.reasons,
            })
        })
        .collect()
}

/// Ranks paths for `locate`, then truncates to `options.max`. `all_paths` is called only when the
/// candidates produced no match and the search is not exact: the oracle then scores every file.
pub fn rank_files_with_fallback(
    paths: &[String],
    all_paths: &mut dyn FnMut() -> Vec<String>,
    query: &str,
    options: &RankOptions,
) -> Vec<LocateResult> {
    let prepared = FileQuery::new(query, options);
    let mut results = score_paths(paths, &prepared);
    if results.is_empty() && !options.exact {
        results = score_paths(&all_paths(), &prepared);
    }
    results.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| utf16_len(&a.relative_path).cmp(&utf16_len(&b.relative_path)))
            .then_with(|| compare_code_points(&a.relative_path, &b.relative_path))
    });
    results.truncate(options.max);
    results
}

/// Ranks paths for `locate`; sorted, truncated to `options.max`. When nothing matches and the
/// search is not exact the same `paths` are all there is to score (the store hands over every path
/// when its prefilter finds nothing); use [`rank_files_with_fallback`] to supply a wider list.
pub fn rank_files(paths: &[String], query: &str, options: &RankOptions) -> Vec<LocateResult> {
    rank_files_with_fallback(paths, &mut Vec::new, query, options)
}

// ── References ────────────────────────────────────────────────────

/// `matchesReference`.
fn matches_reference(reference_name: &str, query: &str, exact: bool) -> bool {
    if exact {
        return matches_exact_name(reference_name, query);
    }
    let lower_name = normalize_text(reference_name);
    let lower_query = normalize_text(query);
    lower_name.contains(&lower_query)
        || normalize_text(last_qualified_segment(reference_name)).contains(&lower_query)
}

/// `referenceScore`.
fn reference_score(name: &str, query: &str, from: Option<&str>, path: &str, exact: bool) -> i64 {
    let mut score: i64 = if matches_exact_name(name, query) {
        100
    } else {
        0
    };
    if score == 0 && !exact {
        let lower_name = normalize_text(name);
        let lower_query = normalize_text(query);
        if lower_name.starts_with(&lower_query) {
            score = 80;
        } else if lower_name.contains(&lower_query) {
            score = 60;
        }
    }
    score + 10 * path_prefix_similarity(from, Some(path)) as i64
}

fn reference_kind_str(kind: ReferenceKind) -> &'static str {
    match kind {
        ReferenceKind::Import => "import",
        ReferenceKind::Export => "export",
        ReferenceKind::Usage => "usage",
        ReferenceKind::Member => "member",
    }
}

fn compare_entries(a: &RefEntry, b: &RefEntry) -> Ordering {
    compare_code_points(&a.relative_path, &b.relative_path)
        .then_with(|| a.reference.line.cmp(&b.reference.line))
        .then_with(|| a.reference.column.cmp(&b.reference.column))
        .then_with(|| {
            compare_code_points(
                reference_kind_str(a.reference.kind),
                reference_kind_str(b.reference.kind),
            )
        })
        .then_with(|| compare_code_points(&a.reference.name, &b.reference.name))
        .then_with(|| {
            compare_code_points(
                a.reference.source.as_deref().unwrap_or(""),
                b.reference.source.as_deref().unwrap_or(""),
            )
        })
        .then_with(|| {
            compare_code_points(
                a.reference.context_symbol.as_deref().unwrap_or(""),
                b.reference.context_symbol.as_deref().unwrap_or(""),
            )
        })
}

/// Deviation `R2`: when some definition or reference has the query's exact name (or last qualified
/// segment), drops the partial-name ones (`ackCommand` also matches `issueAttackCommand`); import
/// and export entries matched through their module source are kept. Returns how many were dropped;
/// without an exact-name entry nothing changes.
pub fn trim_references_to_exact(grouped: &mut Grouped, query: &str) -> usize {
    let exact_ref = |entry: &RefEntry| matches_exact_name(&entry.reference.name, query);
    let any_exact = grouped
        .definitions
        .iter()
        .any(|entry| matches_exact_name(&entry.symbol.name, query))
        || [
            &grouped.exports,
            &grouped.imports,
            &grouped.usages,
            &grouped.members,
        ]
        .iter()
        .any(|group| group.iter().any(exact_ref));
    if !any_exact {
        return 0;
    }
    let lower_query = normalize_text(query);
    let keep = |entry: &RefEntry| {
        exact_ref(entry)
            || (!matches_reference(&entry.reference.name, query, false)
                && entry
                    .reference
                    .source
                    .as_deref()
                    .is_some_and(|source| normalize_text(source).contains(&lower_query)))
    };
    let before = grouped.definitions.len()
        + grouped.exports.len()
        + grouped.imports.len()
        + grouped.usages.len()
        + grouped.members.len();
    grouped
        .definitions
        .retain(|entry| matches_exact_name(&entry.symbol.name, query));
    grouped.exports.retain(keep);
    grouped.imports.retain(keep);
    grouped.usages.retain(keep);
    grouped.members.retain(keep);
    before
        - (grouped.definitions.len()
            + grouped.exports.len()
            + grouped.imports.len()
            + grouped.usages.len()
            + grouped.members.len())
}

/// Groups and orders definitions and references for `refs`. `symbols` are `(relative_path, symbol)`
/// in per-file order; `references` are `(row_id, relative_path, reference)` from both the name and
/// the source query (duplicates by `row_id` merged here, first wins). `options.max` and
/// `options.kinds` are ignored.
pub fn rank_references(
    symbols: &[(String, SymbolInfo)],
    references: &[(i64, String, ReferenceInfo)],
    query: &str,
    options: &RankOptions,
) -> Grouped {
    let exact = options.exact;
    let from = options.from.as_deref();
    let lower_query = normalize_text(query);
    let mut grouped = Grouped::default();

    for (path, symbol) in symbols {
        if matches_reference(&symbol.name, query, exact) {
            grouped.definitions.push(DefinitionEntry {
                relative_path: path.clone(),
                symbol: symbol.clone(),
            });
        }
    }

    let mut seen: HashSet<i64> = HashSet::new();
    for (row_id, path, reference) in references {
        if !seen.insert(*row_id) {
            continue;
        }
        let source_hit = reference.source.as_deref().is_some_and(|source| {
            !source.is_empty() && normalize_text(source).contains(&lower_query)
        });
        if !matches_reference(&reference.name, query, exact) && !source_hit {
            continue;
        }
        let entry = RefEntry {
            relative_path: path.clone(),
            reference: reference.clone(),
            score: reference_score(&reference.name, query, from, path, exact),
        };
        match reference.kind {
            ReferenceKind::Export => grouped.exports.push(entry),
            ReferenceKind::Import => grouped.imports.push(entry),
            ReferenceKind::Member => grouped.members.push(entry),
            ReferenceKind::Usage => grouped.usages.push(entry),
        }
    }

    grouped.definitions.sort_by(|a, b| {
        compare_code_points(&a.relative_path, &b.relative_path)
            .then_with(|| a.symbol.line_start.cmp(&b.symbol.line_start))
    });
    grouped.exports.sort_by(compare_entries);
    grouped.imports.sort_by(compare_entries);
    grouped.usages.sort_by(compare_entries);
    grouped.members.sort_by(compare_entries);
    grouped
}
