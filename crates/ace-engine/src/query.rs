//! Lexical `ace query`: candidate retrieval, scoring, grouping and ordering.
//! Contract: `plans/rust-port/contracts/query.md` (sections 2-5); oracle `src/query.ts` and
//! `src/index-store.ts` (`queryCandidates`).
//!
//! Hybrid and embed-only ranking are milestone 3. The places where they branch off are marked
//! `// milestone 3:`; nothing here embeds anything.
//!
//! Scoring keeps compact entries (indexes into the candidates plus the bucket hits) and builds
//! the serialisable [`QueryMatch`] only for the results that are returned.

use ace_core::SymbolKind;
use ace_core::deviation::{self, Deviation};
use ace_core::envelope::{MatchType, QueryMatch, QueryMode};
use ace_core::relevance::{
    QueryTerms, build_query_terms, escape_like_pattern, last_path_segment, last_qualified_segment,
    normalize_path, path_prefix_similarity, required_semantic_hits,
};
use ace_core::text::{compare_code_points, js_lower, js_trim};
use ace_store::{CandidateFile, CandidateSymbol, Store, StoreResult};
use std::cmp::Ordering;
use std::collections::HashMap;

/// Symbol results kept per file before the final ordering.
const MAX_SYMBOLS_PER_FILE: usize = 2;

/// One file that may hold results, with what seeded it (`QueryCandidate`).
#[derive(Debug, Clone, PartialEq)]
pub struct QueryCandidate {
    /// Path, symbols and imports (row-id order; `lineStart` order for the all-files fallback).
    pub file: CandidateFile,
    pub seed_score: i64,
    /// Ordered subset of `seed-fts`, `seed-dense` (milestone 3), `seed-path`, `seed-import`.
    pub reasons: Vec<&'static str>,
    /// Query tokens the seeds matched, in the order they were first matched.
    pub matched_tokens: Vec<String>,
}

/// Everything `run_query` needs besides the candidates (`QueryOptions`).
#[derive(Debug, Clone)]
pub struct QueryOptions<'a> {
    pub query: &'a str,
    pub from: Option<&'a str>,
    pub max: usize,
    pub exact: bool,
    /// Empty means no kind filter.
    pub kinds: &'a [SymbolKind],
    pub symbols_only: bool,
    pub files_only: bool,
    /// False when `--max` was given at all (even `--max=`).
    pub apply_score_cutoff: bool,
    /// milestone 3: `Hybrid` and `Dense` also need the dense hits (`options.dense`).
    pub mode: QueryMode,
}

/// The tokens retrieval uses: the semantic tokens, or the raw tokens when there are none.
fn query_tokens(terms: &QueryTerms) -> &[String] {
    if terms.semantic_tokens.is_empty() {
        &terms.raw_tokens
    } else {
        &terms.semantic_tokens
    }
}

/// `"t1" OR "t2"` with embedded quotes doubled.
fn fts_query(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

#[derive(Debug, Default)]
struct Seed {
    score: i64,
    reasons: Vec<&'static str>,
    matched_tokens: Vec<String>,
}

impl Seed {
    fn reason(&mut self, reason: &'static str) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    fn token(&mut self, token: &str) {
        if !self.matched_tokens.iter().any(|t| t == token) {
            self.matched_tokens.push(token.to_string());
        }
    }
}

/// Seeds in first-seen order.
#[derive(Debug, Default)]
struct Seeds {
    order: Vec<(i64, Seed)>,
    index: HashMap<i64, usize>,
}

impl Seeds {
    fn get(&mut self, file_id: i64) -> &mut Seed {
        let slot = *self.index.entry(file_id).or_insert_with(|| {
            self.order.push((file_id, Seed::default()));
            self.order.len() - 1
        });
        &mut self.order[slot].1
    }
}

/// `queryCandidates` (contract section 3): FTS, path and import seeds; every file when nothing
/// seeded. `max` is the parsed `--max`.
pub fn seed_candidates(
    store: &Store,
    terms: &QueryTerms,
    max: usize,
) -> StoreResult<Vec<QueryCandidate>> {
    let tokens = query_tokens(terms);
    let fts_limit = max.saturating_mul(20).max(100);
    let mut seeds = Seeds::default();

    let fts = fts_query(tokens);
    if !fts.is_empty() {
        // An FTS error yields no rows, as in the oracle.
        if let Ok(rows) = store.fts_symbol_matches(&fts, fts_limit) {
            for (rowid, _rank) in rows {
                let Some(row) = store.query_symbol_seed(rowid)? else {
                    continue;
                };
                let seed = seeds.get(row.file_id);
                seed.score += if seed.reasons.contains(&"seed-fts") {
                    12
                } else {
                    70
                };
                seed.reason("seed-fts");
                let haystack = js_lower(&format!(
                    "{} {} {}",
                    row.name,
                    row.signature,
                    row.doc_comment.as_deref().unwrap_or("")
                ));
                for token in tokens {
                    if haystack.contains(token.as_str()) {
                        seed.token(token);
                    }
                }
            }
        }
    }

    // milestone 3: dense seeds (`seed-dense`, 70 then 12, in rank order) go here when the gate
    // produced dense hits.

    // `relativePath LIKE %token% COLLATE NOCASE`, token by token (one pass over the files).
    for (token, ids) in tokens.iter().zip(store.file_ids_by_path_tokens(tokens)?) {
        for id in ids {
            let seed = seeds.get(id);
            seed.score += 28;
            seed.reason("seed-path");
            seed.token(token);
        }
    }

    // `source LIKE %token% OR names LIKE %token%`, token by token (one pass over the imports).
    for (token, ids) in tokens.iter().zip(store.file_ids_by_import_tokens(tokens)?) {
        for id in ids {
            let seed = seeds.get(id);
            seed.score += 20;
            seed.reason("seed-import");
            seed.token(token);
        }
    }

    // Deviation `Q1`: files with a symbol whose name contains the whole query are added (as
    // `search` does), so a file the other seeds missed is not lost just because something else
    // seeded. Only when something seeded: the all-files fallback decision stays the oracle's. Such a
    // file gets no seed score, reason or token, so every other candidate scores as before.
    if !seeds.order.is_empty() && deviation::active(Deviation::Q1) {
        let pattern = format!("%{}%", escape_like_pattern(&terms.normalized_raw_query));
        for id in store.file_ids_by_symbol_name_like(&pattern)? {
            seeds.get(id);
        }
    }

    if seeds.order.is_empty() {
        return Ok(store
            .all_candidate_files()?
            .into_iter()
            .map(|file| QueryCandidate {
                file,
                seed_score: 0,
                reasons: Vec::new(),
                matched_tokens: Vec::new(),
            })
            .collect());
    }

    let ids: Vec<i64> = seeds.order.iter().map(|(id, _)| *id).collect();
    let mut files: HashMap<i64, CandidateFile> = store
        .candidate_files(&ids)?
        .into_iter()
        .map(|file| (file.id, file))
        .collect();
    let mut candidates = Vec::with_capacity(seeds.order.len());
    for (id, seed) in seeds.order {
        if let Some(file) = files.remove(&id) {
            candidates.push(QueryCandidate {
                file,
                seed_score: seed.score,
                reasons: seed.reasons,
                matched_tokens: seed.matched_tokens,
            });
        }
    }
    candidates.sort_by(|a, b| {
        b.seed_score
            .cmp(&a.seed_score)
            .then_with(|| compare_code_points(&a.file.relative_path, &b.file.relative_path))
    });
    Ok(candidates)
}

// ── scoring ──────────────────────────────────────────────────────

/// Where a token hit (`matchedOn` prefix).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    /// A seed token; the index is into the candidate's `matched_tokens`.
    Candidate,
    Name,
    Signature,
    Doc,
    Path,
    Import,
}

impl Bucket {
    fn label(self) -> &'static str {
        match self {
            Bucket::Candidate => "candidate",
            Bucket::Name => "name",
            Bucket::Signature => "signature",
            Bucket::Doc => "doc",
            Bucket::Path => "path",
            Bucket::Import => "import",
        }
    }
}

/// A scored symbol or file match, by index; turned into a [`QueryMatch`] only when returned.
#[derive(Debug, Clone)]
struct Entry {
    candidate: usize,
    /// The symbol's index in the candidate's file (also set for a collapsed file match).
    symbol: Option<usize>,
    match_type: MatchType,
    score: f64,
    lexical_score: Option<f64>,
    /// `matchedOn` in order: bucket and token index (semantic, or seed for `Candidate`).
    hits: Vec<(Bucket, u32)>,
    primary_reason: &'static str,
    reasons: Vec<&'static str>,
    /// Indexes of the matched semantic tokens, in query order.
    matched_tokens: Vec<u32>,
    matched_count: usize,
}

struct PreparedQuery<'a> {
    terms: &'a QueryTerms,
    normalized_path_query: String,
    minimum_semantic_hits: usize,
}

struct PreparedCandidate {
    path: String,
    basename: String,
    bias: usize,
}

/// `text` lower-cased into `out` (ASCII fast path; JavaScript `toLowerCase` otherwise).
fn lower_into(out: &mut String, text: &str) {
    out.clear();
    if text.is_ascii() {
        out.push_str(text);
        out.make_ascii_lowercase();
    } else {
        out.push_str(&js_lower(text));
    }
}

/// Reused lower-case buffers for one symbol.
#[derive(Default)]
struct Scratch {
    name: String,
    qualified: String,
    signature: String,
    doc: String,
    hits: Vec<(Bucket, u32)>,
    matched: Vec<bool>,
}

fn add_bucket(
    bucket: Bucket,
    tokens: &[String],
    haystacks: &[&str],
    hits: &mut Vec<(Bucket, u32)>,
    matched: &mut [bool],
) -> bool {
    let mut any = false;
    for (index, token) in tokens.iter().enumerate() {
        if haystacks.iter().any(|hay| hay.contains(token.as_str())) {
            any = true;
            matched[index] = true;
            hits.push((bucket, index as u32));
        }
    }
    any
}

fn matched_indexes(matched: &[bool]) -> Vec<u32> {
    matched
        .iter()
        .enumerate()
        .filter(|(_, hit)| **hit)
        .map(|(index, _)| index as u32)
        .collect()
}

/// `scoreSymbol` (contract section 4).
fn score_symbol(
    candidate_index: usize,
    symbol_index: usize,
    symbol: &CandidateSymbol,
    prepared: &PreparedCandidate,
    options: &QueryOptions<'_>,
    query: &PreparedQuery<'_>,
    scratch: &mut Scratch,
) -> Option<Entry> {
    if !options.kinds.is_empty() && !options.kinds.contains(&symbol.kind) {
        return None;
    }
    let terms = query.terms;
    let semantic = &terms.semantic_tokens;
    let query_text = terms.normalized_raw_query.as_str();
    lower_into(&mut scratch.name, &symbol.name);
    lower_into(&mut scratch.qualified, last_qualified_segment(&symbol.name));
    let name = scratch.name.as_str();
    let qualified = scratch.qualified.as_str();

    let exact_name = name == query_text;
    let exact_qualified = qualified == query_text;
    let prefix_name = !exact_name
        && !exact_qualified
        && !query_text.is_empty()
        && (name.starts_with(query_text) || qualified.starts_with(query_text));

    scratch.hits.clear();
    scratch.matched.clear();
    scratch.matched.resize(semantic.len(), false);
    let (mut name_hit, mut signature_hit, mut doc_hit, mut path_hit) = (false, false, false, false);
    if !semantic.is_empty() {
        lower_into(&mut scratch.signature, &symbol.signature);
        lower_into(
            &mut scratch.doc,
            symbol.doc_comment.as_deref().unwrap_or(""),
        );
        name_hit = add_bucket(
            Bucket::Name,
            semantic,
            &[name, qualified],
            &mut scratch.hits,
            &mut scratch.matched,
        );
        signature_hit = add_bucket(
            Bucket::Signature,
            semantic,
            &[scratch.signature.as_str()],
            &mut scratch.hits,
            &mut scratch.matched,
        );
        doc_hit = add_bucket(
            Bucket::Doc,
            semantic,
            &[scratch.doc.as_str()],
            &mut scratch.hits,
            &mut scratch.matched,
        );
        path_hit = add_bucket(
            Bucket::Path,
            semantic,
            &[prepared.path.as_str()],
            &mut scratch.hits,
            &mut scratch.matched,
        );
    }

    if options.exact && !exact_name && !exact_qualified {
        return None;
    }
    let matched_count = scratch.matched.iter().filter(|hit| **hit).count();
    if !options.exact && matched_count < query.minimum_semantic_hits {
        return None;
    }

    let mut reasons: Vec<&'static str> = Vec::new();
    let mut score = matched_count as i64 * 220;
    if matched_count == semantic.len() && matched_count > 1 {
        score += 220;
        reasons.push("full-coverage");
    }
    if exact_name {
        score += 1600;
        reasons.push("exact-name");
    } else if exact_qualified {
        score += 1525;
        reasons.push("exact-qualified");
    } else if prefix_name {
        score += 1000;
        reasons.push("prefix-name");
    } else if name_hit {
        score += 760;
        reasons.push("name-token");
    }
    if path_hit {
        score += 120;
        reasons.push("path-token");
    }
    if signature_hit {
        score += 70;
        reasons.push("signature-token");
    }
    if doc_hit {
        score += 65;
        reasons.push("doc-token");
    }
    if symbol.exported {
        score += 25;
        reasons.push("exported");
    }
    if prepared.bias > 0 {
        score += prepared.bias as i64 * 12;
        reasons.push("path-bias");
    }

    let primary_reason = if exact_name || exact_qualified {
        "exact"
    } else if prefix_name {
        "prefix"
    } else if name_hit {
        "name"
    } else if doc_hit {
        "doc"
    } else if signature_hit {
        "signature"
    } else if path_hit {
        "path"
    } else {
        "candidate"
    };

    let score = score as f64;
    Some(Entry {
        candidate: candidate_index,
        symbol: Some(symbol_index),
        match_type: MatchType::Symbol,
        score,
        lexical_score: Some(score),
        hits: scratch.hits.clone(),
        primary_reason,
        reasons,
        matched_tokens: matched_indexes(&scratch.matched),
        matched_count,
    })
}

/// `scoreFile` (contract section 4).
fn score_file(
    candidate_index: usize,
    candidate: &QueryCandidate,
    prepared: &PreparedCandidate,
    options: &QueryOptions<'_>,
    query: &PreparedQuery<'_>,
) -> Option<Entry> {
    let semantic = &query.terms.semantic_tokens;
    let normalized_query = query.normalized_path_query.as_str();
    let path = prepared.path.as_str();
    let basename = prepared.basename.as_str();

    let mut hits: Vec<(Bucket, u32)> = Vec::new();
    let mut matched = vec![false; semantic.len()];
    // Seed tokens that are not semantic tokens still count (stopword-only queries).
    let mut extra_seed_tokens = 0usize;
    for (index, token) in candidate.matched_tokens.iter().enumerate() {
        hits.push((Bucket::Candidate, index as u32));
        match semantic.iter().position(|t| t == token) {
            Some(position) => matched[position] = true,
            None => extra_seed_tokens += 1,
        }
    }

    let exact_path = path == normalized_query;
    let exact_basename = basename == normalized_query;
    let prefix_path = !exact_path
        && !exact_basename
        && !normalized_query.is_empty()
        && (path.starts_with(normalized_query) || basename.starts_with(normalized_query));
    let (mut path_hit, mut import_hit) = (false, false);
    if !semantic.is_empty() {
        path_hit = add_bucket(Bucket::Path, semantic, &[path], &mut hits, &mut matched);
        let imports = candidate
            .file
            .imports
            .iter()
            .map(|entry| format!("{} {}", entry.source, entry.names.join(" ")))
            .collect::<Vec<_>>()
            .join(" ");
        let imports = js_lower(&imports);
        import_hit = add_bucket(
            Bucket::Import,
            semantic,
            &[imports.as_str()],
            &mut hits,
            &mut matched,
        );
    }

    if options.exact && !exact_path && !exact_basename {
        return None;
    }
    let matched_count = matched.iter().filter(|hit| **hit).count() + extra_seed_tokens;
    if !options.exact && matched_count < query.minimum_semantic_hits {
        return None;
    }

    let mut reasons: Vec<&'static str> = candidate.reasons.clone();
    let mut score = matched_count as i64 * 190 + candidate.seed_score.min(180);
    if matched_count == semantic.len() && matched_count > 1 {
        score += 180;
        reasons.push("full-coverage");
    }
    if exact_path {
        score += 1700;
        reasons.push("exact-path");
    } else if exact_basename {
        score += 1625;
        reasons.push("exact-basename");
    } else if prefix_path {
        if basename.starts_with(normalized_query) {
            score += 925;
            reasons.push("prefix-basename");
        } else {
            score += 975;
            reasons.push("prefix-path");
        }
    } else if path_hit {
        score += 520;
        reasons.push("path-token");
    }
    if import_hit {
        score += 80;
        reasons.push("import-token");
    }
    if prepared.bias > 0 {
        score += prepared.bias as i64 * 10;
        reasons.push("path-bias");
    }

    let primary_reason = if exact_path || exact_basename {
        "exact"
    } else if prefix_path || path_hit {
        "path"
    } else if import_hit {
        "import"
    } else {
        "candidate"
    };

    Some(Entry {
        candidate: candidate_index,
        symbol: None,
        match_type: MatchType::File,
        score: score as f64,
        lexical_score: None,
        hits,
        primary_reason,
        reasons,
        matched_tokens: matched_indexes(&matched),
        matched_count,
    })
}

/// `collapseSymbolToFileMatch` in lexical mode.
fn collapse(symbol: &Entry) -> Entry {
    // milestone 3: hybrid and dense subtract 0.01 instead of 80 and copy the rank fields.
    let mut reasons = symbol.reasons.clone();
    reasons.push("symbol-derived");
    Entry {
        candidate: symbol.candidate,
        symbol: symbol.symbol,
        match_type: MatchType::File,
        score: (symbol.score - 80.0).max(0.0),
        lexical_score: None,
        hits: symbol.hits.clone(),
        primary_reason: match symbol.primary_reason {
            "prefix" | "exact" => symbol.primary_reason,
            _ => "candidate",
        },
        reasons,
        matched_tokens: symbol.matched_tokens.clone(),
        matched_count: symbol.matched_count,
    }
}

/// `runQuery` (contract sections 4-5).
pub fn run_query(candidates: &[QueryCandidate], options: &QueryOptions<'_>) -> Vec<QueryMatch> {
    let terms = build_query_terms(options.query);
    // Deviation `Q2`: a query with no token at all (`!!!`) matches nothing, instead of every
    // candidate with nothing matched (`--exact` still compares the whole text).
    if terms.raw_tokens.is_empty() && !options.exact && deviation::active(Deviation::Q2) {
        if !candidates.is_empty() {
            deviation::fired(Deviation::Q2);
        }
        return Vec::new();
    }
    let query = PreparedQuery {
        terms: &terms,
        normalized_path_query: normalize_path(js_trim(options.query)),
        minimum_semantic_hits: required_semantic_hits(terms.semantic_tokens.len()),
    };
    let prepared: Vec<PreparedCandidate> = candidates
        .iter()
        .map(|candidate| PreparedCandidate {
            path: normalize_path(&candidate.file.relative_path),
            basename: last_path_segment(&candidate.file.relative_path),
            bias: path_prefix_similarity(options.from, Some(&candidate.file.relative_path)),
        })
        .collect();

    let line_of = |entry: &Entry| -> u32 {
        match (entry.match_type, entry.symbol) {
            (MatchType::Symbol, Some(index)) => {
                candidates[entry.candidate].file.symbols[index].line_start
            }
            _ => 0,
        }
    };
    // `sortQueryMatches`.
    let compare = |a: &Entry, b: &Entry| -> Ordering {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| match (a.match_type, b.match_type) {
                (MatchType::Symbol, MatchType::File) => Ordering::Less,
                (MatchType::File, MatchType::Symbol) => Ordering::Greater,
                _ => Ordering::Equal,
            })
            .then_with(|| {
                compare_code_points(
                    &candidates[a.candidate].file.relative_path,
                    &candidates[b.candidate].file.relative_path,
                )
            })
            .then_with(|| line_of(a).cmp(&line_of(b)))
    };

    // Symbol matches, in candidate order, with the best one per candidate.
    // milestone 3: `Dense` scores no lexical symbols; `Hybrid` adds dense-only hits and replaces
    // scores with scaled reciprocal-rank fusion.
    let mut symbols: Vec<Entry> = Vec::new();
    let mut best: Vec<Option<usize>> = vec![None; candidates.len()];
    let mut scratch = Scratch::default();
    for (candidate_index, candidate) in candidates.iter().enumerate() {
        for (symbol_index, symbol) in candidate.file.symbols.iter().enumerate() {
            if let Some(entry) = score_symbol(
                candidate_index,
                symbol_index,
                symbol,
                &prepared[candidate_index],
                options,
                &query,
                &mut scratch,
            ) {
                let slot = &mut best[candidate_index];
                let better = match *slot {
                    None => true,
                    Some(current) => compare(&entry, &symbols[current]) == Ordering::Less,
                };
                if better {
                    *slot = Some(symbols.len());
                }
                symbols.push(entry);
            }
        }
    }

    // File matches: collapsed ones (candidate order), then scored ones (candidate order).
    let mut files: Vec<Entry> = Vec::new();
    if !options.symbols_only {
        // Deviation `Q5`: with `--kinds`, a file only appears as its best kind-matching symbol
        // (collapsed), never as a scored file match.
        let filter_files = !options.kinds.is_empty() && deviation::active(Deviation::Q5);
        let mut scored: Vec<Entry> = Vec::new();
        for (candidate_index, candidate) in candidates.iter().enumerate() {
            let entry = score_file(
                candidate_index,
                candidate,
                &prepared[candidate_index],
                options,
                &query,
            );
            let entry = match entry {
                Some(_) if filter_files => {
                    deviation::fired(Deviation::Q5);
                    None
                }
                entry => entry,
            };
            match entry {
                Some(entry) => scored.push(entry),
                None => {
                    if let Some(index) = best[candidate_index] {
                        files.push(collapse(&symbols[index]));
                    }
                }
            }
        }
        // milestone 3: in `Hybrid`, scored files are ranked by lexical score and re-scored by RRF.
        files.extend(scored);
    }

    // Per-file cap. A candidate's symbols are contiguous, so groups follow candidate order.
    let mut capped: Vec<Entry> = Vec::new();
    if !options.files_only {
        let mut start = 0;
        while start < symbols.len() {
            let mut end = start + 1;
            while end < symbols.len() && symbols[end].candidate == symbols[start].candidate {
                end += 1;
            }
            let mut group: Vec<&Entry> = symbols[start..end].iter().collect();
            group.sort_by(|a, b| compare(a, b));
            capped.extend(group.into_iter().take(MAX_SYMBOLS_PER_FILE).cloned());
            start = end;
        }
    }

    let mut all: Vec<Entry> = capped;
    all.extend(files);
    all.sort_by(|a, b| compare(a, b));

    // Deviation `Q1` fires when a file seeded only by symbol name gives a result: in a seeded
    // candidate list every other candidate has a seed reason.
    let name_seeds =
        deviation::active(Deviation::Q1) && candidates.iter().any(|c| !c.reasons.is_empty());
    let mut selected: Vec<&Entry> = Vec::new();
    let mut symbol_files: Vec<usize> = Vec::new();
    for entry in &all {
        if selected.len() >= options.max {
            break;
        }
        let mut kept_tie = false;
        if options.apply_score_cutoff && selected.len() >= 3 {
            let top = selected[0].score;
            let previous = selected[selected.len() - 1].score;
            if entry.score < previous * 0.7 || entry.score < top * 0.5 {
                // Deviation `Q7`: an entry tied with the last selected one is never cut.
                if entry.score < previous || !deviation::active(Deviation::Q7) {
                    break;
                }
                kept_tie = true;
            }
        }
        if entry.match_type == MatchType::File && symbol_files.contains(&entry.candidate) {
            continue;
        }
        if kept_tie {
            deviation::fired(Deviation::Q7);
        }
        if name_seeds && candidates[entry.candidate].reasons.is_empty() {
            deviation::fired(Deviation::Q1);
        }
        selected.push(entry);
        if entry.match_type == MatchType::Symbol {
            symbol_files.push(entry.candidate);
        }
    }

    selected
        .into_iter()
        .map(|entry| materialise(entry, candidates, &terms))
        .collect()
}

fn materialise(entry: &Entry, candidates: &[QueryCandidate], terms: &QueryTerms) -> QueryMatch {
    let candidate = &candidates[entry.candidate];
    let path = &candidate.file.relative_path;
    let semantic = &terms.semantic_tokens;
    let matched_on = entry
        .hits
        .iter()
        .map(|(bucket, index)| {
            let token = match bucket {
                Bucket::Candidate => &candidate.matched_tokens[*index as usize],
                _ => &semantic[*index as usize],
            };
            format!("{}:{token}", bucket.label())
        })
        .collect();
    let matched_tokens = entry
        .matched_tokens
        .iter()
        .map(|index| semantic[*index as usize].clone())
        .collect();
    let symbol = match (entry.match_type, entry.symbol) {
        (MatchType::Symbol, Some(index)) => Some(&candidate.file.symbols[index]),
        _ => None,
    };
    QueryMatch {
        file: path.clone(),
        line: symbol.map(|s| s.line_start),
        kind: symbol.map(|s| s.kind),
        symbol: symbol.map(|s| s.name.clone()),
        signature: symbol.map(|s| s.signature.clone()),
        score: entry.score,
        matched_on,
        suggested_command: match symbol {
            Some(symbol) => format!("ace inspect {path} --symbol {}", symbol.name),
            None => format!("ace inspect {path}"),
        },
        match_type: entry.match_type,
        primary_reason: entry.primary_reason,
        reasons: entry.reasons.clone(),
        matched_tokens,
        matched_semantic_tokens: entry.matched_count,
        total_semantic_tokens: semantic.len(),
        lexical_score: entry.lexical_score,
        lexical_rank: None,
        dense_rank: None,
        dense_similarity: None,
    }
}
