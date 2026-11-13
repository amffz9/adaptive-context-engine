//! `ace query`: candidate retrieval, scoring, grouping and ordering, lexical, hybrid and dense.
//! Contracts: `plans/rust-port/contracts/query.md` (sections 2-5) and `embeddings.md` (sections
//! 7.2 and 8); oracle `src/query.ts` and `src/index-store.ts` (`queryCandidates`). Nothing here
//! embeds anything: the dense hits come from the command.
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
use ace_store::vectors::DenseHit;
use ace_store::{CandidateFile, CandidateSymbol, Store, StoreResult, fts_query};
use std::cmp::Ordering;
use std::collections::HashMap;

/// Deviation `X4-body`: body rows read per query token (best bm25 first).
const BODY_ROWS_PER_TOKEN: usize = 2000;
/// Deviation `X4-body`: what a token found only in a body earns a symbol, against 220 for a token
/// found in its name, signature, doc or path. Two body-only tokens (220) still rank above any
/// one-token backfill (at most about 180).
const BODY_TOKEN_SYMBOL: i64 = 110;
/// The same for a file entry (190 for a token found in the path or imports).
const BODY_TOKEN_FILE: i64 = 95;
/// Deviation `X4-body`: seed score of a file with a body hit.
const BODY_SEED_SCORE: i64 = 30;

/// Symbol results kept per file before the final ordering.
const MAX_SYMBOLS_PER_FILE: usize = 2;

/// Reciprocal-rank fusion (hybrid mode): `(RRF_SCALE * w) / (RRF_K + rank)`.
const RRF_K: f64 = 60.0;
const RRF_SCALE: f64 = 1000.0;
const W_LEXICAL: f64 = 1.0;
const W_DENSE: f64 = 0.7;
const W_FILE: f64 = 0.8;
/// Dense-mode symbol scores are similarity times this.
const DENSE_SCALE: f64 = 1000.0;
/// Outside lexical mode a collapsed file match sits this far below its symbol.
const COLLAPSE_EPSILON: f64 = 0.01;
/// Deviation `Q8`: a backfill entry's score is divided by this. The best a one-token backfill
/// can reach is about 1,800, so about 180 against the 380 a gated file match starts at.
const BACKFILL_DIVISOR: f64 = 10.0;

fn rrf(rank: Option<u32>, weight: f64) -> f64 {
    match rank {
        Some(rank) if rank > 0 => (RRF_SCALE * weight) / (RRF_K + f64::from(rank)),
        _ => 0.0,
    }
}

/// One file that may hold results, with what seeded it (`QueryCandidate`).
#[derive(Debug, Clone, PartialEq)]
pub struct QueryCandidate {
    /// Path, symbols and imports (row-id order; `lineStart` order for the all-files fallback).
    pub file: CandidateFile,
    pub seed_score: i64,
    /// Ordered subset of `seed-fts`, `seed-dense`, `seed-path`, `seed-import`.
    pub reasons: Vec<&'static str>,
    /// Query tokens the seeds matched, in the order they were first matched.
    pub matched_tokens: Vec<String>,
    /// Deviation `X4-body`: which semantic tokens (bit `i` is token `i`) occur in the body text of
    /// a symbol (key: its id) or of the lines no symbol owns (key `0`).
    pub body_hits: HashMap<i64, u64>,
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
    pub mode: QueryMode,
    /// Nearest-vector hits in rank order (ignored in lexical mode).
    pub dense: &'a [DenseHit],
}

/// The tokens retrieval uses: the semantic tokens, or the raw tokens when there are none.
fn query_tokens(terms: &QueryTerms) -> &[String] {
    if terms.semantic_tokens.is_empty() {
        &terms.raw_tokens
    } else {
        &terms.semantic_tokens
    }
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

/// `queryCandidates` (contract section 3): FTS, dense, path and import seeds; every file when
/// nothing seeded. `max` is the parsed `--max`; `dense` the nearest-vector hits (may be empty).
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
pub fn seed_candidates(
    store: &Store,
    terms: &QueryTerms,
    max: usize,
    dense: &[DenseHit],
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

    // Deviation `X4-body`: files whose body text has a query word, with the tokens per symbol.
    // Only the semantic tokens (they are what scoring counts), at most 64 of them.
    let mut body_hits: HashMap<i64, HashMap<i64, u64>> = HashMap::new();
    if deviation::active(Deviation::X4Body) && !terms.semantic_tokens.is_empty() {
        for (index, token) in terms.semantic_tokens.iter().take(64).enumerate() {
            let query = format!("\"{}\"", token.replace('"', "\"\""));
            // An FTS error yields no rows, as for the other full-text seeds.
            let Ok(rowids) = store.body_matches(&query, BODY_ROWS_PER_TOKEN) else {
                continue;
            };
            for (rowid, file_id) in rowids {
                let key = rowid.max(0);
                *body_hits
                    .entry(file_id)
                    .or_default()
                    .entry(key)
                    .or_insert(0) |= 1 << index;
            }
        }
        // File ids in ascending order keep the seed order stable.
        let mut ids: Vec<i64> = body_hits.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let seed = seeds.get(id);
            if !seed.reasons.contains(&"seed-body") {
                seed.score += BODY_SEED_SCORE;
                seed.reason("seed-body");
            }
        }
    }

    // Dense seeds (`embeddings.md` 7.2): the first hit of a file is a strong seed, later hits of
    // the same file add a little; in rank order.
    if !dense.is_empty() {
        let mut ordered: Vec<&DenseHit> = dense.iter().collect();
        ordered.sort_by_key(|hit| hit.rank);
        for hit in ordered {
            let seed = seeds.get(hit.file_id);
            seed.score += if seed.reasons.contains(&"seed-dense") {
                12
            } else {
                70
            };
            seed.reason("seed-dense");
        }
    }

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

    // Deviation `Q9`: files with a symbol whose name contains one query token are added too. The
    // full-text seeds above only match whole words (`database` does not find `initDatabase`) while
    // scoring matches substrings, so such a file was never scored. Same rules as `Q1`: no seed
    // score, reason or token, and only when something seeded.
    if !seeds.order.is_empty() && deviation::active(Deviation::Q9) {
        let patterns: Vec<String> = tokens
            .iter()
            .map(|token| format!("%{}%", escape_like_pattern(token)))
            .collect();
        for id in store.file_ids_by_symbol_name_like_any(&patterns)? {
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
                body_hits: HashMap::new(),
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
                body_hits: body_hits.remove(&id).unwrap_or_default(),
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
    /// Deviation `X4-body`: a body text word.
    Body,
    /// The `dense` entry of `matchedOn` (no token).
    Dense,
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
            Bucket::Body => "body",
            Bucket::Dense => "dense",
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
    lexical_rank: Option<u32>,
    dense_rank: Option<u32>,
    dense_similarity: Option<f64>,
    /// `matchedOn` in order: bucket and token index (semantic, or seed for `Candidate`).
    hits: Vec<(Bucket, u32)>,
    primary_reason: &'static str,
    reasons: Vec<&'static str>,
    /// Indexes of the matched semantic tokens, in query order.
    matched_tokens: Vec<u32>,
    matched_count: usize,
    /// Deviation `Q8`: below the coverage gate, kept only as backfill (score divided by
    /// [`BACKFILL_DIVISOR`], so it ranks after everything that passes the gate).
    backfill: bool,
    /// Deviation `X4-body`: matched tokens found only in body text (counted in `matched_count`).
    body_only: usize,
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
    /// Deviation `X4-body`: the body-text tokens of the symbol being scored (bit per token).
    body_mask: u64,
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
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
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
    let mut body_only = 0usize;
    for index in 0..semantic.len().min(64) {
        if scratch.body_mask >> index & 1 == 1 && !scratch.matched[index] {
            scratch.matched[index] = true;
            scratch.hits.push((Bucket::Body, index as u32));
            body_only += 1;
        }
    }

    if options.exact && !exact_name && !exact_qualified {
        return None;
    }
    let matched_count = scratch.matched.iter().filter(|hit| **hit).count();
    let mut backfill = false;
    if !options.exact && matched_count < query.minimum_semantic_hits {
        if matched_count == 0 || !deviation::active(Deviation::Q8) {
            return None;
        }
        backfill = true;
    }

    let mut reasons: Vec<&'static str> = Vec::new();
    let mut score = (matched_count - body_only) as i64 * 220 + body_only as i64 * BODY_TOKEN_SYMBOL;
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
    if body_only > 0 {
        reasons.push("body-token");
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
    } else if body_only > 0 {
        "body"
    } else {
        "candidate"
    };

    let mut score = score as f64;
    if backfill {
        score /= BACKFILL_DIVISOR;
    }
    Some(Entry {
        candidate: candidate_index,
        symbol: Some(symbol_index),
        match_type: MatchType::Symbol,
        score,
        lexical_score: Some(score),
        lexical_rank: None,
        dense_rank: None,
        dense_similarity: None,
        hits: scratch.hits.clone(),
        primary_reason,
        reasons,
        matched_tokens: matched_indexes(&scratch.matched),
        matched_count,
        backfill,
        body_only,
    })
}

/// `scoreFile` (contract section 4).
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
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
    let mut body_only = 0usize;
    if let Some(mask) = candidate.body_hits.get(&0) {
        for (index, hit) in matched.iter_mut().enumerate().take(64) {
            if mask >> index & 1 == 1 && !*hit {
                *hit = true;
                hits.push((Bucket::Body, index as u32));
                body_only += 1;
            }
        }
    }

    if options.exact && !exact_path && !exact_basename {
        return None;
    }
    let matched_count = matched.iter().filter(|hit| **hit).count() + extra_seed_tokens;
    let mut backfill = false;
    if !options.exact && matched_count < query.minimum_semantic_hits {
        if matched_count == 0 || !deviation::active(Deviation::Q8) {
            return None;
        }
        backfill = true;
    }

    let mut reasons: Vec<&'static str> = candidate.reasons.clone();
    let mut score = (matched_count - body_only) as i64 * 190
        + body_only as i64 * BODY_TOKEN_FILE
        + candidate.seed_score.min(180);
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
    } else if body_only > 0 {
        "body"
    } else {
        "candidate"
    };

    Some(Entry {
        candidate: candidate_index,
        symbol: None,
        match_type: MatchType::File,
        score: if backfill {
            score as f64 / BACKFILL_DIVISOR
        } else {
            score as f64
        },
        lexical_score: None,
        lexical_rank: None,
        dense_rank: None,
        dense_similarity: None,
        hits,
        primary_reason,
        reasons,
        matched_tokens: matched_indexes(&matched),
        matched_count,
        backfill,
        body_only,
    })
}

/// `buildDenseSymbolMatch`: a dense hit that did not pass the lexical gate (`embeddings.md`
/// 8.1). `None` when `--kinds` excludes the symbol (`--exact` never reaches dense ranking).
fn dense_symbol(
    candidate_index: usize,
    symbol_index: usize,
    symbol: &CandidateSymbol,
    hit: &DenseHit,
    options: &QueryOptions<'_>,
) -> Option<Entry> {
    if !options.kinds.is_empty() && !options.kinds.contains(&symbol.kind) {
        return None;
    }
    Some(Entry {
        candidate: candidate_index,
        symbol: Some(symbol_index),
        match_type: MatchType::Symbol,
        score: 0.0,
        lexical_score: None,
        lexical_rank: None,
        dense_rank: Some(hit.rank),
        dense_similarity: Some(hit.similarity),
        hits: vec![(Bucket::Dense, 0)],
        primary_reason: "dense",
        reasons: vec!["dense"],
        matched_tokens: Vec::new(),
        matched_count: 0,
        backfill: false,
        body_only: 0,
    })
}

/// `collapseSymbolToFileMatch`: 80 below the symbol in lexical mode, [`COLLAPSE_EPSILON`] below
/// it (with its rank fields) otherwise; never below 0.
fn collapse(symbol: &Entry, mode: QueryMode) -> Entry {
    let mut reasons = symbol.reasons.clone();
    reasons.push("symbol-derived");
    let lexical = mode == QueryMode::Lexical;
    Entry {
        candidate: symbol.candidate,
        symbol: symbol.symbol,
        match_type: MatchType::File,
        score: if lexical {
            (symbol.score - 80.0).max(0.0)
        } else {
            (symbol.score - COLLAPSE_EPSILON).max(0.0)
        },
        lexical_score: if lexical { None } else { symbol.lexical_score },
        lexical_rank: if lexical { None } else { symbol.lexical_rank },
        dense_rank: if lexical { None } else { symbol.dense_rank },
        dense_similarity: if lexical {
            None
        } else {
            symbol.dense_similarity
        },
        hits: symbol.hits.clone(),
        primary_reason: match symbol.primary_reason {
            "prefix" | "exact" => symbol.primary_reason,
            _ => "candidate",
        },
        reasons,
        matched_tokens: symbol.matched_tokens.clone(),
        matched_count: symbol.matched_count,
        backfill: symbol.backfill,
        body_only: symbol.body_only,
    }
}

/// `runQuery` (contract sections 4-5).
#[expect(
    clippy::too_many_lines,
    reason = "predates the 100-line limit; split it when it is next changed"
)]
pub fn run_query(candidates: &[QueryCandidate], options: &QueryOptions<'_>) -> Vec<QueryMatch> {
    let terms = build_query_terms(options.query);
    // Deviation `Q2`: a lexical query with no token at all (`!!!`) matches nothing, instead of
    // every candidate with nothing matched (`--exact` still compares the whole text). Lexical mode
    // only: in hybrid and dense mode the query vector can still answer a query with no tokens.
    if terms.raw_tokens.is_empty()
        && !options.exact
        && options.mode == QueryMode::Lexical
        && deviation::active(Deviation::Q2)
    {
        if !candidates.is_empty() {
            deviation::fired(Deviation::Q2);
        }
        return Vec::new();
    }
    // Deviation `Q2` (hybrid half): with no token the lexical side has nothing to say, so only the
    // dense hits are returned instead of the dense hits fused with arbitrary lexical candidates.
    let skip_lexical = terms.raw_tokens.is_empty()
        && !options.exact
        && options.mode == QueryMode::Hybrid
        && deviation::active(Deviation::Q2);
    if skip_lexical && !candidates.is_empty() {
        deviation::fired(Deviation::Q2);
    }
    let prepared: Vec<PreparedCandidate> = candidates
        .iter()
        .map(|candidate| PreparedCandidate {
            path: normalize_path(&candidate.file.relative_path),
            basename: last_path_segment(&candidate.file.relative_path),
            bias: path_prefix_similarity(options.from, Some(&candidate.file.relative_path)),
        })
        .collect();
    let query = PreparedQuery {
        terms: &terms,
        normalized_path_query: normalize_path(js_trim(options.query)),
        minimum_semantic_hits: required_semantic_hits(terms.semantic_tokens.len()),
    };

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

    // `sortByKeyDesc`: a key descending, then path, then line.
    let by_key_desc = |key_a: f64, key_b: f64, a: &Entry, b: &Entry| -> Ordering {
        key_b
            .partial_cmp(&key_a)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                compare_code_points(
                    &candidates[a.candidate].file.relative_path,
                    &candidates[b.candidate].file.relative_path,
                )
            })
            .then_with(|| line_of(a).cmp(&line_of(b)))
    };
    let mode = options.mode;

    // `collectSymbolMatches`: lexical matches (with their dense hit, if any) and dense-only hits,
    // in candidate order.
    let mut dense_by_id: HashMap<i64, &DenseHit> = HashMap::new();
    if mode != QueryMode::Lexical {
        for hit in options.dense {
            dense_by_id.entry(hit.symbol_id).or_insert(hit);
        }
    }
    let mut lexical: Vec<Entry> = Vec::new();
    let mut dense_only: Vec<Entry> = Vec::new();
    let mut scratch = Scratch::default();
    for (candidate_index, candidate) in candidates.iter().enumerate() {
        for (symbol_index, symbol) in candidate.file.symbols.iter().enumerate() {
            let hit = dense_by_id.get(&symbol.id).copied();
            scratch.body_mask = candidate.body_hits.get(&symbol.id).copied().unwrap_or(0);
            let entry = if mode == QueryMode::Dense || skip_lexical {
                None
            } else {
                score_symbol(
                    candidate_index,
                    symbol_index,
                    symbol,
                    &prepared[candidate_index],
                    options,
                    &query,
                    &mut scratch,
                )
            };
            match (entry, hit) {
                (Some(mut entry), hit) => {
                    if let Some(hit) = hit {
                        entry.dense_rank = Some(hit.rank);
                        entry.dense_similarity = Some(hit.similarity);
                        entry.reasons.push("dense");
                        entry.hits.push((Bucket::Dense, 0));
                    }
                    lexical.push(entry);
                }
                (None, Some(hit)) => {
                    if let Some(entry) =
                        dense_symbol(candidate_index, symbol_index, symbol, hit, options)
                    {
                        dense_only.push(entry);
                    }
                }
                (None, None) => {}
            }
        }
    }
    let symbols: Vec<Entry> = match mode {
        QueryMode::Lexical => lexical,
        QueryMode::Dense => {
            for entry in &mut dense_only {
                entry.score = entry.dense_similarity.unwrap_or(0.0) * DENSE_SCALE;
            }
            dense_only
        }
        QueryMode::Hybrid => {
            lexical.sort_by(|a, b| {
                by_key_desc(
                    a.lexical_score.unwrap_or(a.score),
                    b.lexical_score.unwrap_or(b.score),
                    a,
                    b,
                )
            });
            for (position, entry) in lexical.iter_mut().enumerate() {
                entry.lexical_rank = Some(position as u32 + 1);
            }
            let mut fused = lexical;
            fused.append(&mut dense_only);
            for entry in &mut fused {
                entry.score = rrf(entry.lexical_rank, W_LEXICAL) + rrf(entry.dense_rank, W_DENSE);
            }
            fused
        }
    };

    // The best symbol per file, over the symbol list in its order (earlier wins ties).
    let mut best: Vec<Option<usize>> = vec![None; candidates.len()];
    for (index, entry) in symbols.iter().enumerate() {
        let slot = &mut best[entry.candidate];
        let better = match *slot {
            None => true,
            Some(current) => compare(entry, &symbols[current]) == Ordering::Less,
        };
        if better {
            *slot = Some(index);
        }
    }

    // File matches: collapsed ones (candidate order), then scored ones (candidate order, or in
    // hybrid mode by lexical file score, re-scored by RRF).
    let mut files: Vec<Entry> = Vec::new();
    if !options.symbols_only {
        // Deviation `Q5`: with `--kinds`, a file only appears as its best kind-matching symbol
        // (collapsed), never as a scored file match.
        let filter_files = !options.kinds.is_empty() && deviation::active(Deviation::Q5);
        let mut scored: Vec<Entry> = Vec::new();
        for (candidate_index, candidate) in candidates.iter().enumerate() {
            let entry = if mode == QueryMode::Dense || skip_lexical {
                None
            } else {
                score_file(
                    candidate_index,
                    candidate,
                    &prepared[candidate_index],
                    options,
                    &query,
                )
            };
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
                        files.push(collapse(&symbols[index], mode));
                    }
                }
            }
        }
        if mode == QueryMode::Hybrid {
            scored.sort_by(|a, b| by_key_desc(a.score, b.score, a, b));
            for (position, entry) in scored.iter_mut().enumerate() {
                let rank = position as u32 + 1;
                entry.lexical_score = Some(entry.score);
                entry.lexical_rank = Some(rank);
                entry.score = rrf(Some(rank), W_FILE);
            }
        }
        files.extend(scored);
    }

    // Per-file cap over the symbol list, groups in first-appearance order.
    let mut capped: Vec<Entry> = Vec::new();
    if !options.files_only {
        let mut group_of: Vec<Option<usize>> = vec![None; candidates.len()];
        let mut groups: Vec<Vec<&Entry>> = Vec::new();
        for entry in &symbols {
            let slot = &mut group_of[entry.candidate];
            let group = *slot.get_or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[group].push(entry);
        }
        for mut group in groups {
            group.sort_by(|a, b| compare(a, b));
            capped.extend(group.into_iter().take(MAX_SYMBOLS_PER_FILE).cloned());
        }
    }

    let mut all: Vec<Entry> = capped;
    all.extend(files);
    all.sort_by(|a, b| compare(a, b));

    // Deviation `Q1` fires when a file seeded only by symbol name gives a result: in a seeded
    // candidate list every other candidate has a seed reason.
    let name_seeds = (deviation::active(Deviation::Q1) || deviation::active(Deviation::Q9))
        && candidates.iter().any(|c| !c.reasons.is_empty());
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
            if deviation::active(Deviation::Q1) {
                deviation::fired(Deviation::Q1);
            }
            if deviation::active(Deviation::Q9) {
                deviation::fired(Deviation::Q9);
            }
        }
        if entry.backfill {
            deviation::fired(Deviation::Q8);
        }
        if entry.body_only > 0 || candidates[entry.candidate].reasons == ["seed-body"] {
            deviation::fired(Deviation::X4Body);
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
                Bucket::Dense => return bucket.label().to_string(),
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
        lexical_rank: entry.lexical_rank,
        dense_rank: entry.dense_rank,
        dense_similarity: entry.dense_similarity,
    }
}
