//! One function per command: typed request in, envelope out. Packet P9.
//! Contract: `plans/rust-port/contracts/indexer-commands.md`.
//! Oracle: `src/engine.ts` (command bodies 397-726, `runAce` 1095-1180), `src/retrieval.ts`
//! (`inspectData`), `src/index-store.ts` (`searchFilesDetailed`, `findReferencesDetailed`,
//! `listDirectory`, `getStatsSummary`).

use crate::embed::{self, EmbedSettings};
use crate::indexer::{
    self, IndexHooks, IndexOptions, IndexSummary, node_relative, resolve_against,
};
use crate::location::{self, Env};
use crate::query;
use crate::ranking::{self, RankOptions};
use ace_core::deviation::{self, Deviation};
use ace_core::embedding::{
    BatchSize, DEFAULT_EMBED_BATCH_SIZE, EmbedDevice, EmbedDtype, resolve_embed_model,
};
use ace_core::envelope::QueryMode;
use ace_core::envelope::{CliError, Envelope, ErrorCode, SCHEMA_VERSION, Suggestion};
use ace_core::extensions::extension_of;
use ace_core::relevance::build_query_terms;
use ace_core::relevance::tokenize_text;
use ace_core::request::{
    BenchmarkRequest, Command, EmbedRequest, InspectRequest, LsRequest, QueryRequest,
    QueryTextRequest, RefsRequest, Request,
};
use ace_core::text::{compare_code_points, js_round, js_trim};
use ace_core::{RetrievalLevel, SymbolKind};
use ace_embed::{DefaultLoader, EmbedError, Embedder, EmbedderLoader, LoadRequest};
use ace_store::vectors::{DenseHit, nearest};
use ace_store::{Store, StoreError};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Everything a command reads from the process environment, so tests can pass their own.
#[derive(Debug, Clone, Default)]
pub struct RunEnv {
    pub env: Env,
    pub index: IndexOptions,
    /// Embedder settings (`ACE_EMBEDDER`, `ACE_EMBED_MODEL`, `ACE_MODEL_CACHE`, `ACE_THREADS`).
    pub embed: EmbedSettings,
}

impl RunEnv {
    /// `ACE_ROOT`, `ACE_INDEX_DIR`, `XDG_CACHE_HOME`, `HOME`, `GIT_*`, `ACE_THREADS`,
    /// `ACE_TRACE_STAGES` and the embedder settings from the process environment (`cwd` resolves
    /// a relative `ACE_MODEL_CACHE` or `HOME`).
    pub fn from_process(cwd: &Path) -> Self {
        let var = |name: &str| std::env::var(name).ok();
        RunEnv {
            env: Env {
                ace_root: var("ACE_ROOT"),
                ace_index_dir: var("ACE_INDEX_DIR"),
                xdg_cache_home: var("XDG_CACHE_HOME"),
                home: var("HOME"),
                any_git_var: std::env::vars_os()
                    .any(|(key, _)| key.to_string_lossy().starts_with("GIT_")),
            },
            index: IndexOptions::from_env(),
            embed: EmbedSettings::from_process(cwd),
        }
    }
}

/// The opened index for one resolved root.
#[derive(Debug)]
pub struct Context {
    pub root: PathBuf,
    pub store: Store,
    pub init: IndexSummary,
}

fn internal(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Internal, message)
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::new(ErrorCode::Usage, message)
}

fn store_error(error: StoreError) -> CliError {
    internal(error.to_string())
}

fn not_found_or_no_match(exact: bool, message: String) -> CliError {
    CliError::new(
        if exact {
            ErrorCode::NoMatch
        } else {
            ErrorCode::NotFound
        },
        message,
    )
}

/// Runs one parsed request against the index for the resolved root (process environment, the
/// default embedder loader).
pub fn run(
    request: &Request,
    cwd: &Path,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    run_with(
        request,
        cwd,
        &RunEnv::from_process(cwd),
        &DefaultLoader,
        hooks,
    )
}

/// Resolves the root, opens its index and (except for `inspect`) brings it up to date.
pub fn open_context(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
    initialize: bool,
) -> Result<Context, CliError> {
    let root = location::resolve_root(cwd, &env.env, request.global.root.as_deref())?;
    hooks.root(&root);
    let index = location::locate_index(&root, cwd, &env.env)?;
    let mut store = Store::open(&index.db_path).map_err(store_error)?;
    let init = if initialize {
        let summary = indexer::index_project_with(&root, &mut store, hooks, &env.index)?;
        if summary.indexed > 0 {
            hooks.indexed(&summary);
        }
        summary
    } else {
        IndexSummary::default()
    };
    Ok(Context { root, store, init })
}

/// [`run`] with an explicit environment and embedder loader (`embed` and `query` load through it).
pub fn run_with(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let initialize = !matches!(request.command, Command::Inspect(_));
    match &request.command {
        Command::Help { .. } => Err(internal("help is handled by the front end")),
        Command::DumpIndex => Err(internal("debug dump-index is handled by dump_index")),
        Command::Reindex => crate::maintenance::cmd_reindex(
            &crate::maintenance::ReindexRequest {
                root: request.global.root.clone(),
            },
            cwd,
            env,
            hooks,
        ),
        Command::Cache(cache) => {
            crate::maintenance::run_cache(cache, cwd, &env.env, location::now_ms(), hooks)
        }
        command => {
            let mut context = open_context(request, cwd, env, hooks, initialize)?;
            match command {
                Command::Inspect(inspect) => cmd_inspect(&mut context, inspect, env, hooks),
                Command::Locate(query) => cmd_locate(&context, query),
                Command::Search(query) => cmd_search(&context, query),
                Command::Refs(refs) if !refs.more.is_empty() => cmd_refs_many(&context, refs),
                Command::Refs(refs) => cmd_refs(&context, refs),
                Command::Query(query) => cmd_query(&mut context, query, env, loader, hooks),
                Command::Grep(grep) => cmd_grep(&context, grep),
                Command::Embed(embed) => cmd_embed(&mut context, embed, env, loader, hooks),
                Command::Benchmark(bench) => cmd_benchmark(&context, bench, env, loader),
                Command::Ls(ls) => cmd_ls(&context, ls),
                Command::Stats => cmd_stats(&context),
                Command::Help { .. }
                | Command::DumpIndex
                | Command::Reindex
                | Command::Cache(_) => Err(internal("unreachable command")),
            }
        }
    }
}

fn envelope(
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

/// `parseKindFlags` (second half): validates the kind names the front end already split, trimmed
/// and lower-cased (`--kinds` is split on `,`; `--kind` is not).
fn parse_kinds(names: &[String]) -> Result<Vec<SymbolKind>, CliError> {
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

/// `Number.parseInt(raw, 10)`: leading whitespace, an optional sign, then digits.
fn parse_int(raw: &str) -> Option<i64> {
    let text = js_trim(raw);
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let end = digits
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    let value: i64 = digits[..end].parse().unwrap_or(i64::MAX);
    Some(if negative { -value } else { value })
}

/// `parseMax`: absent or empty is `fallback` (20 for search and locate, 5 for query); otherwise
/// a positive integer.
///
/// Deviation `A50`: absent is `fallback`; otherwise the trimmed value must be all ASCII digits
/// and positive (`--max=`, `3x`, `+3` are usage errors).
fn parse_max(raw: Option<&str>, fallback: usize) -> Result<usize, CliError> {
    if !deviation::active(Deviation::A50) {
        return oracle_parse_max(raw, fallback);
    }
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
    if oracle_parse_max(Some(raw), fallback).is_ok() {
        deviation::fired(Deviation::A50);
    }
    Err(usage(format!("Invalid --max value: {raw}")))
}

/// The oracle's `parseMax` (`Number.parseInt` prefix rules, empty is absent).
fn oracle_parse_max(raw: Option<&str>, fallback: usize) -> Result<usize, CliError> {
    let Some(raw) = raw.filter(|text| !text.is_empty()) else {
        return Ok(fallback);
    };
    match parse_int(raw) {
        Some(value) if value > 0 => Ok(usize::try_from(value).unwrap_or(usize::MAX)),
        _ => Err(usage(format!("Invalid --max value: {raw}"))),
    }
}

/// `resolveFrom`: `relative(root, resolve(root, from))`, absent when empty.
/// Deviation `W1`: `--in` values as one matcher over relative paths. A value without wildcards is a
/// path prefix (`crates/core`, `src/a.rs`); one without `/` also matches any path component
/// (`tests`). `*` matches within one segment, `**` across segments, `?` one character, as in
/// `rg -g` (`*.rs`, `crates/**/tests`). A path matches when any value does.
struct PathFilter(Vec<regex::Regex>);

impl PathFilter {
    fn new(values: &[String]) -> Result<Option<Self>, CliError> {
        if values.is_empty() || !deviation::active(Deviation::W1) {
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
        deviation::fired(Deviation::W1);
        Ok(Some(Self(out)))
    }

    fn keeps(&self, path: &str) -> bool {
        self.0.iter().any(|pattern| pattern.is_match(path))
    }
}

fn keeps(filter: &Option<PathFilter>, path: &str) -> bool {
    filter.as_ref().is_none_or(|filter| filter.keeps(path))
}

/// `W1`: how many matches `--in` hid, so a too-narrow filter is visible.
fn outside_in(stats: &mut Value, hidden: usize) {
    if hidden > 0 {
        stats["outsideIn"] = json!(hidden);
    }
}

fn hidden_suffix(hidden: usize) -> String {
    if hidden > 0 {
        format!(" under --in ({hidden} outside it)")
    } else {
        String::new()
    }
}

fn insert_within(map: &mut Map<String, Value>, within: &[String]) {
    if !within.is_empty() && deviation::active(Deviation::W1) {
        map.insert("in".into(), json!(within));
    }
}

fn resolve_from(root: &Path, from: Option<&str>) -> Option<String> {
    let from = from.filter(|text| !text.is_empty())?;
    Some(node_relative(root, &resolve_against(root, from)))
}

fn insert_from(map: &mut Map<String, Value>, from: &Option<String>) {
    if let Some(from) = from {
        map.insert("from".into(), Value::String(from.clone()));
    }
}

fn required<'a>(value: &'a Option<String>, message: &str) -> Result<&'a str, CliError> {
    value
        .as_deref()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| usage(message))
}

// ── search ───────────────────────────────────────────────────────

const SEARCH_USAGE: &str = "Usage: ace search <query> [--max N] [--kinds class,method,property] [--exact] [--all] [--from path] [--json] [--quiet]";

/// Deviation `C2`: `stats.more`, the results `--max` left out, when there are any.
fn insert_more(stats: &mut Value, more: usize) {
    if more > 0 && deviation::active(Deviation::C2) {
        deviation::fired(Deviation::C2);
        stats["more"] = json!(more);
    }
}

fn cmd_search(context: &Context, request: &QueryRequest) -> Result<Envelope, CliError> {
    let query = required(&request.query, SEARCH_USAGE)?;
    let exact = request.exact;
    let from = resolve_from(&context.root, request.from.as_deref());
    let kinds = parse_kinds(&request.kinds)?;
    let options = RankOptions {
        exact,
        kinds,
        from: from.clone(),
        max: usize::MAX,
    };
    let store = &context.store;
    let mut load = |text: &str| store.search_candidates(text, &tokenize_text(text));
    let mut results =
        ranking::rank_symbols_with(&mut load, query, &options).map_err(store_error)?;
    let within = PathFilter::new(&request.within)?;
    let mut hidden = 0;
    if within.is_some() {
        let mut outside: Vec<_> = results
            .iter()
            .filter(|result| !keeps(&within, &result.relative_path))
            .cloned()
            .collect();
        if deviation::active(Deviation::S1) && !request.all {
            ranking::trim_to_exact_matches(&mut outside);
        }
        hidden = outside.len();
        results.retain(|result| keeps(&within, &result.relative_path));
    }
    // `S1`: a whole-name hit answers the question; `--all` keeps the long tail.
    let mut trimmed = 0;
    if deviation::active(Deviation::S1) && !request.all {
        trimmed = ranking::trim_to_exact_matches(&mut results);
        if trimmed > 0 {
            deviation::fired(Deviation::S1);
        }
    }
    // `C2`: how many ranked results `--max` left out, reported so the cut is visible.
    let ranked = results.len();
    results.truncate(parse_max(request.max.as_deref(), 20)?);
    let more = ranked - results.len();
    if results.is_empty() {
        return Err(not_found_or_no_match(
            exact,
            format!(
                "No symbols matching \"{query}\" found{}.",
                hidden_suffix(hidden)
            ),
        ));
    }
    let matches: Vec<Value> = results
        .iter()
        .map(|result| {
            json!({
                "file": result.relative_path,
                "lineStart": result.symbol.line_start,
                "lineEnd": result.symbol.line_end,
                "kind": result.symbol.kind.as_str(),
                "name": result.symbol.name,
                "signature": result.symbol.signature,
                "exported": result.symbol.exported,
                "score": result.score,
                "reasons": result.reasons,
                "tokens": result.symbol.tokens,
                "nameMatch": result.name_match,
            })
        })
        .collect();
    let mut data = Map::new();
    data.insert("query".into(), Value::String(query.to_string()));
    data.insert("exact".into(), Value::Bool(exact));
    insert_from(&mut data, &from);
    insert_within(&mut data, &request.within);
    data.insert(
        "nameMatched".into(),
        Value::Bool(results.iter().any(|result| result.name_match)),
    );
    data.insert("results".into(), Value::Array(matches));
    let suggestions = results
        .iter()
        .take(3)
        .map(|result| Suggestion {
            label: format!("inspect {}", result.symbol.name),
            command: format!(
                "ace inspect {} --symbol {}",
                result.relative_path, result.symbol.name
            ),
        })
        .collect();
    let mut stats = json!({"resultCount": results.len()});
    insert_more(&mut stats, more);
    outside_in(&mut stats, hidden);
    if trimmed > 0 {
        stats["trimmed"] = json!(trimmed);
    }
    Ok(envelope(
        context,
        "search",
        Value::Object(data),
        suggestions,
        stats,
    ))
}

// ── locate ───────────────────────────────────────────────────────

const LOCATE_USAGE: &str =
    "Usage: ace locate <path-fragment> [--max N] [--exact] [--from path] [--json] [--quiet]";

fn cmd_locate(context: &Context, request: &QueryRequest) -> Result<Envelope, CliError> {
    let query = required(&request.query, LOCATE_USAGE)?;
    let exact = request.exact;
    let from = resolve_from(&context.root, request.from.as_deref());
    let store = &context.store;
    let paths = store
        .locate_candidates(query, &ranking::path_query_tokens(query))
        .map_err(store_error)?;
    let mut all_error: Option<StoreError> = None;
    let mut all_paths = || match store.all_files() {
        Ok(rows) => rows.into_iter().map(|row| row.relative_path).collect(),
        Err(error) => {
            all_error = Some(error);
            Vec::new()
        }
    };
    let options = RankOptions {
        exact,
        kinds: Vec::new(),
        from: from.clone(),
        max: usize::MAX,
    };
    let mut results = ranking::rank_files_with_fallback(&paths, &mut all_paths, query, &options);
    if let Some(error) = all_error {
        return Err(store_error(error));
    }
    // `C2`: how many ranked results `--max` left out, reported so the cut is visible.
    let ranked = results.len();
    results.truncate(parse_max(request.max.as_deref(), 20)?);
    let more = ranked - results.len();
    if results.is_empty() {
        return Err(not_found_or_no_match(
            exact,
            format!("No indexed files matching \"{query}\" found."),
        ));
    }
    let rows: Vec<Value> = results
        .iter()
        .map(|result| {
            json!({
                "file": result.relative_path,
                "score": result.score,
                "matchedOn": result.reasons,
                "suggestedCommand": format!("ace inspect {}", result.relative_path),
            })
        })
        .collect();
    let mut data = Map::new();
    data.insert("query".into(), Value::String(query.to_string()));
    data.insert("exact".into(), Value::Bool(exact));
    insert_from(&mut data, &from);
    data.insert("results".into(), Value::Array(rows));
    let suggestions = results
        .iter()
        .take(3)
        .map(|result| Suggestion {
            label: format!("inspect {}", result.relative_path),
            command: format!("ace inspect {}", result.relative_path),
        })
        .collect();
    Ok(envelope(
        context,
        "locate",
        Value::Object(data),
        suggestions,
        {
            let mut stats = json!({"resultCount": results.len()});
            insert_more(&mut stats, more);
            stats
        },
    ))
}

// ── refs ─────────────────────────────────────────────────────────

const GREP_USAGE: &str =
    "Usage: ace grep <text> [--regex] [--ignore-case] [--max N] [--from path] [--json] [--quiet]";

/// Files `grep` skips: larger than this, or with a NUL byte in their first 8 KiB.
const GREP_MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Deviation `R3`: whole-word occurrences of `name` in the indexed text files, leaving out the lines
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

/// Longest line `grep` shows, in characters.
const GREP_TEXT_CHARS: usize = 200;

/// Deviation `T1`: every line of the indexed files that holds the text (or matches `--regex`), in
/// path order (files under `--from` first), each with its innermost enclosing symbol from the
/// index, so "where is this text, and in which function" is one call. `--max` (default 50) caps
/// the lines shown; `stats.total` and `stats.files` count all of them.
fn cmd_grep(
    context: &Context,
    request: &ace_core::request::GrepRequest,
) -> Result<Envelope, CliError> {
    let text = required(&request.pattern, GREP_USAGE)?;
    let max = parse_max(request.max.as_deref(), 50)?;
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
        let hits: Vec<(u32, &str)> = content
            .lines()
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
        for (line, raw) in hits.into_iter().take(max - results.len()) {
            let enclosing = symbols
                .iter()
                .filter(|s| s.line_start <= line && line <= s.line_end)
                .min_by_key(|s| (s.line_end - s.line_start, std::cmp::Reverse(s.line_start)));
            let squeezed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            let shown = if squeezed.chars().count() > GREP_TEXT_CHARS {
                let cut: String = squeezed.chars().take(GREP_TEXT_CHARS).collect();
                format!("{}…", cut.trim_end())
            } else {
                squeezed
            };
            let mut map = Map::new();
            map.insert("file".into(), Value::String(file.relative_path.clone()));
            map.insert("line".into(), json!(line));
            map.insert("text".into(), Value::String(shown));
            if let Some(symbol) = enclosing {
                map.insert("symbol".into(), Value::String(symbol.name.clone()));
                map.insert(
                    "symbolKind".into(),
                    Value::String(symbol.kind.as_str().into()),
                );
                map.insert("symbolLine".into(), json!(symbol.line_start));
                map.insert("symbolEnd".into(), json!(symbol.line_end));
                // `T3`: the definition itself, so its line needs no check.
                if deviation::active(Deviation::T3) {
                    map.insert(
                        "symbolSignature".into(),
                        Value::String(symbol.signature.clone()),
                    );
                }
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
    deviation::fired(Deviation::T1);
    let shown = results.len();
    let mut data = Map::new();
    data.insert("pattern".into(), Value::String(text.to_string()));
    data.insert("regex".into(), Value::Bool(request.regex));
    data.insert("ignoreCase".into(), Value::Bool(request.ignore_case));
    insert_from(&mut data, &from);
    insert_within(&mut data, &request.within);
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

/// Longest source line `refs` shows for a reference (deviation `R1`), in characters.
const REFS_TEXT_CHARS: usize = 160;

/// Source lines of the files `refs` reports, read once per file (deviation `R1`).
struct SourceLines<'a> {
    root: &'a Path,
    files: HashMap<String, Option<Vec<String>>>,
}

impl<'a> SourceLines<'a> {
    fn new(root: &'a Path) -> Self {
        Self {
            root,
            files: HashMap::new(),
        }
    }

    /// The 1-based `line` of `relative_path` as written (deviation `R4` reads the text before a
    /// reference's column).
    fn raw(&mut self, relative_path: &str, line: u32) -> Option<String> {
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
    fn line(&mut self, relative_path: &str, line: u32) -> Option<String> {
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

const REFS_USAGE: &str =
    "Usage: ace refs <symbol> [--exact] [--all] [--from path] [--json] [--quiet]";

/// Deviation `R3`: `refs a b c` runs `refs` once per name; `data.names` holds each name's data and
/// stats, or its not-found message, so one missing name does not fail the others.
fn cmd_refs_many(context: &Context, request: &RefsRequest) -> Result<Envelope, CliError> {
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
    deviation::fired(Deviation::R3);
    let count = names.len();
    Ok(envelope(
        context,
        "refs",
        json!({ "names": names }),
        Vec::new(),
        json!({ "names": count }),
    ))
}

/// Deviation `R4`: `Owner::name` (or `Owner.name`) as its two identifiers.
fn qualified_parts(symbol: &str) -> Option<(&str, &str)> {
    if !deviation::active(Deviation::R4) {
        return None;
    }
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

/// Deviation `R4`: keep the definitions of `base` whose parent is `owner`, and the references that
/// name `owner` before `base` (`Owner::base`, `Owner.base`), call it on `self`/`Self`/`this` inside
/// `owner`'s own blocks, or call it on a receiver named like `owner` (`runtime.close()` for
/// `StateRuntime::close`; counted in `guessed`).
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

fn cmd_refs(context: &Context, request: &RefsRequest) -> Result<Envelope, CliError> {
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
        deviation::fired(Deviation::R4);
    }
    let symbol_for_trim = ranked_name;
    let within = PathFilter::new(&request.within)?;
    let mut hidden = 0;
    if within.is_some() {
        let mut outside = grouped.clone();
        if deviation::active(Deviation::R2) && !exact && !request.all {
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
    let mut trimmed = 0;
    if deviation::active(Deviation::R2) && !exact && !request.all {
        trimmed = ranking::trim_references_to_exact(&mut grouped, symbol_for_trim);
        if trimmed > 0 {
            deviation::fired(Deviation::R2);
        }
    }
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
    // `R3`: only definitions matched and nothing was filtered away: check the name as text too.
    let text_check = if deviation::active(Deviation::R3)
        && owner_target.is_none()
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
    // `R1`: each reference carries its source line, so callers read as they would in grep output.
    let with_text = deviation::active(Deviation::R1);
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
                    if let Some(text) = with_text
                        .then(|| lines.line(&entry.relative_path, entry.reference.line))
                        .flatten()
                    {
                        deviation::fired(Deviation::R1);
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

// ── query ────────────────────────────────────────────────────────

const QUERY_USAGE: &str = "Usage: ace query <text> [--max N] [--kinds class,method,property] [--exact] [--from path] [--symbols-only | --files-only] [--no-embed | --embed-only] [--device name] [--explain] [--json] [--quiet]";

/// Written to stderr (unless `--quiet`) when the gate finds no usable vectors.
const EMBED_NOTICE: &str = "ace: run \"ace embed\" to enable semantic results";

/// Deviation `Q11`: for each symbol result that matched a query word only in its body, the line of
/// the symbol with the most matched query words (first on a tie) and its text, so the answer to "where
/// is this text" needs no read.
fn body_match_lines(
    context: &Context,
    results: &[ace_core::envelope::QueryMatch],
) -> Vec<Option<(u32, String)>> {
    let mut out = vec![None; results.len()];
    if !deviation::active(Deviation::Q11) {
        return out;
    }
    let mut lines = SourceLines::new(&context.root);
    for (slot, result) in out.iter_mut().zip(results) {
        let (Some(start), Some(name)) = (result.line, result.symbol.as_deref()) else {
            continue;
        };
        if !result.matched_on.iter().any(|m| m.starts_with("body:")) {
            continue;
        }
        // Every matched word counts toward a line, not only the body-only ones.
        let words: Vec<String> = result
            .matched_tokens
            .iter()
            .map(|w| w.to_lowercase())
            .collect();
        let Ok(Some(file)) = context.store.file_by_path(&result.file) else {
            continue;
        };
        let Some(end) = file
            .symbols
            .iter()
            .find(|s| s.line_start == start && s.name == name)
            .map(|s| s.line_end)
        else {
            continue;
        };
        let mut best: Option<(usize, u32, String)> = None;
        for line in start..=end {
            let Some(text) = lines.line(&result.file, line) else {
                break;
            };
            let lower = text.to_lowercase();
            let hits = words.iter().filter(|w| lower.contains(w.as_str())).count();
            if hits > 0 && best.as_ref().is_none_or(|(most, _, _)| hits > *most) {
                best = Some((hits, line, text));
            }
        }
        *slot = best.map(|(_, line, text)| (line, text));
    }
    out
}

/// Index meta key set once the embed notice has been shown for this index (deviation `Q10`).
const META_EMBED_NOTICE_SHOWN: &str = "embedNoticeShown";

/// Whether the "run ace embed" notice should be written. Deviation `Q10`: only the first time per
/// index that it reaches the user (an agent that runs `query` many times reads it once); the oracle
/// writes it on every query.
fn embed_notice_due(store: &mut Store, hooks: &dyn IndexHooks) -> bool {
    if !deviation::active(Deviation::Q10) {
        return true;
    }
    if matches!(store.get_meta(META_EMBED_NOTICE_SHOWN), Ok(Some(_))) {
        deviation::fired(Deviation::Q10);
        return false;
    }
    if hooks.shows_notices() {
        // Best effort: a failed write only means the notice shows again next time.
        let _ = store.set_meta(META_EMBED_NOTICE_SHOWN, "1");
    }
    true
}

/// Written to stderr (unless `--quiet`) when vectors exist but the model cannot be loaded.
const MODEL_UNAVAILABLE_NOTICE: &str =
    "ace: embedding model unavailable, using lexical search (run \"ace embed\")";

/// Loads the index's model without downloading and embeds the query verbatim.
fn embed_query_text(
    model: &str,
    dtype: EmbedDtype,
    device: EmbedDevice,
    query: &str,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
) -> Result<Vec<f32>, EmbedError> {
    let mut embedder = loader.load(&LoadRequest {
        model,
        fake: env.embed.fake,
        allow_download: false,
        cache_dir: &env.embed.cache_dir,
        threads: env.embed.threads,
        device,
        dtype,
        on_download: None,
    })?;
    embedder.embed_query(query)
}

/// The query gate (`embeddings.md` 7.1): the mode and the dense hits, or the `--embed-only`
/// failures; notices go through `hooks`.
#[allow(clippy::too_many_arguments)]
fn dense_gate(
    root: &Path,
    store: &mut Store,
    request: &QueryTextRequest,
    query: &str,
    max: usize,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<(QueryMode, Vec<DenseHit>), CliError> {
    if request.no_embed || request.exact {
        return Ok((QueryMode::Lexical, Vec::new()));
    }
    let status = store.embedding_status().map_err(store_error)?;
    let has_vectors = status.model.is_some()
        && status.total > 0
        && status.embedded as f64 / status.total as f64 >= 0.5;
    let Some(model) = status.model.clone().filter(|_| has_vectors) else {
        if request.embed_only {
            return Err(CliError::new(
                ErrorCode::EmbedUnavailable,
                if status.model.is_none() {
                    "No embeddings in the index. Run \"ace embed\" first.".to_string()
                } else {
                    format!(
                        "Only {}/{} symbols are embedded. Run \"ace embed\" to finish.",
                        status.embedded, status.total
                    )
                },
            ));
        }
        if embed_notice_due(store, hooks) {
            hooks.notice(EMBED_NOTICE);
        }
        return Ok((QueryMode::Lexical, Vec::new()));
    };
    // The query is embedded at the precision the index was embedded with; the device follows
    // `--device`, `.ace.json` `embedDevice`, `ACE_EMBED_DEVICE`.
    let dtype = status
        .dtype
        .as_deref()
        .and_then(ace_core::embedding::parse_embed_dtype)
        .unwrap_or_default();
    let device = embed::resolve_device(root, request.device.as_deref(), &env.embed)?;
    let query_vector = match embed_query_text(&model, dtype, device, query, env, loader) {
        Ok(vector) => vector,
        Err(error) => {
            let unavailable = match &error {
                EmbedError::Unavailable { .. } => {
                    embed::embed_unavailable_error(&error, &env.embed.cache_dir)
                }
                // Deviation `E-D1`: a stored model outside the registry (e.g. `fake` queried
                // without `ACE_EMBEDDER=fake`) is unavailable, not an internal error (the
                // oracle's defect D1, runs M01 and M02).
                EmbedError::UnknownModel(name) if deviation::active(Deviation::ED1) => {
                    deviation::fired(Deviation::ED1);
                    CliError::new(
                        ErrorCode::EmbedUnavailable,
                        format!(
                            "{} {name} could not be loaded (run \"ace embed\" to embed the index \
                             with a supported model): {}",
                            ace_embed::EMBED_MODEL_UNAVAILABLE,
                            error.message()
                        ),
                    )
                }
                _ => return Err(internal(error.message())),
            };
            if request.embed_only {
                return Err(unavailable);
            }
            hooks.notice(MODEL_UNAVAILABLE_NOTICE);
            return Ok((QueryMode::Lexical, Vec::new()));
        }
    };
    let dense = match store.load_vector_matrix().map_err(store_error)? {
        Some(matrix) => {
            if query_vector.len() != matrix.dim {
                return Err(internal(format!(
                    "Query vector is {}-dim; index is {}-dim",
                    query_vector.len(),
                    matrix.dim
                )));
            }
            nearest(&matrix, &query_vector, max.saturating_mul(4).max(200))
        }
        None => Vec::new(),
    };
    let mode = if request.embed_only {
        QueryMode::Dense
    } else {
        QueryMode::Hybrid
    };
    Ok((mode, dense))
}

/// `cmdQuery` (`engine.ts:738-855`, contracts `query.md` and `embeddings.md` 7-8). Validation
/// order is the oracle's.
fn cmd_query(
    context: &mut Context,
    request: &QueryTextRequest,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    let query = required(&request.query, QUERY_USAGE)?;
    let from = resolve_from(&context.root, request.from.as_deref());
    let kinds = parse_kinds(&request.kinds)?;
    if request.symbols_only && request.files_only {
        return Err(usage(
            "Use either --symbols-only or --files-only, not both.",
        ));
    }
    if request.no_embed && request.embed_only {
        return Err(usage("Use either --no-embed or --embed-only, not both."));
    }
    if request.embed_only && request.exact {
        return Err(usage(
            "--exact is a lexical match; it cannot be combined with --embed-only.",
        ));
    }
    // `--max=` is explicit (no score cutoff) although its value falls back to 5 (oracle); under
    // `A50` it is a usage error, so explicit always means a valid `--max` was given.
    let max_explicit = request.max.is_some();
    let max = parse_max(request.max.as_deref(), 5)?;
    let (mode, dense) = dense_gate(
        &context.root,
        &mut context.store,
        request,
        query,
        max,
        env,
        loader,
        hooks,
    )?;
    let store = &context.store;

    let terms = build_query_terms(query);
    let candidates = query::seed_candidates(store, &terms, max, &dense).map_err(store_error)?;
    let results = query::run_query(
        &candidates,
        &query::QueryOptions {
            query,
            from: from.as_deref(),
            max,
            exact: request.exact,
            kinds: &kinds,
            symbols_only: request.symbols_only,
            files_only: request.files_only,
            apply_score_cutoff: !max_explicit,
            mode,
            dense: &dense,
        },
    );
    if results.is_empty() {
        return Err(not_found_or_no_match(
            request.exact,
            format!("No query results for \"{query}\"."),
        ));
    }

    let suggestions = results
        .iter()
        .take(3)
        .map(|result| Suggestion {
            label: "follow-up".to_string(),
            command: result.suggested_command.clone(),
        })
        .collect();
    let count = results.len();
    let match_lines = body_match_lines(context, &results);
    let mut results_value =
        serde_json::to_value(&results).map_err(|error| internal(error.to_string()))?;
    if let Some(array) = results_value.as_array_mut() {
        for (result, found) in array.iter_mut().zip(match_lines) {
            if let (Some((line, text)), Some(map)) = (found, result.as_object_mut()) {
                deviation::fired(Deviation::Q11);
                map.insert("matchLine".into(), json!(line));
                map.insert("matchText".into(), Value::String(text));
            }
        }
    }
    let mut data = Map::new();
    data.insert("query".into(), Value::String(query.to_string()));
    insert_from(&mut data, &from);
    data.insert("explain".into(), Value::Bool(request.explain));
    data.insert("mode".into(), Value::String(mode.as_str().to_string()));
    data.insert("results".into(), results_value);
    Ok(envelope(
        context,
        "query",
        Value::Object(data),
        suggestions,
        json!({"resultCount": count}),
    ))
}

// ── embed ────────────────────────────────────────────────────────

const EMBED_USAGE: &str = "Usage: ace embed [--model name] [--device name] [--dtype name] [--batch-size N|auto] [--write-batch-size N] [--force] [--profile] [--json] [--quiet]";

const BENCHMARK_USAGE: &str = "Usage: ace benchmark [--model name] [--device name]... [--dtype name]... [--batch-size N]... [--sample-size N] [--json] [--quiet]";

/// `cmdEmbed` (`embeddings.md` 6.2): the index is already up to date; validates, loads the
/// embedder (downloads allowed) and embeds every pending symbol.
fn cmd_embed(
    context: &mut Context,
    request: &EmbedRequest,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
    hooks: &mut dyn IndexHooks,
) -> Result<Envelope, CliError> {
    if !request.positionals.is_empty() {
        return Err(usage(EMBED_USAGE));
    }
    // `--model` (even empty) > `.ace.json` `embedModel` > `ACE_EMBED_MODEL` > default. The
    // config is read (and validated) under the fake too, which then ignores every name.
    let requested = match &request.model {
        Some(model) => Some(model.clone()),
        None => embed::load_embed_model_config(&context.root)?,
    };
    // Device, precision and batch sizes: flag > `.ace.json` > `ACE_EMBED_*` > default.
    let choices = embed::resolve_choices(
        &context.root,
        request.device.as_deref(),
        request.dtype.as_deref(),
        request.batch_size.as_deref(),
        request.write_batch_size.as_deref(),
        &env.embed,
    )?;
    let model = if env.embed.fake {
        ace_core::embedding::FAKE_MODEL
    } else {
        resolve_embed_model(requested.as_deref(), env.embed.env_model.as_deref())
            .map_err(usage)?
            .name
    };

    let start = std::time::Instant::now();
    // Deviation `E-download`: one stderr line per downloaded file, through the command's hooks.
    let hooks_cell = std::cell::RefCell::new(&mut *hooks);
    let announce = |line: &str| {
        if deviation::active(Deviation::EDownload) {
            deviation::fired(Deviation::EDownload);
            hooks_cell.borrow_mut().notice(line);
        }
    };
    let loaded = loader.load(&LoadRequest {
        model,
        fake: env.embed.fake,
        allow_download: true,
        cache_dir: &env.embed.cache_dir,
        threads: env.embed.threads,
        device: choices.device,
        dtype: choices.dtype,
        on_download: Some(&announce),
    });
    let mut embedder: Box<dyn Embedder> =
        loaded.map_err(|error| embed::embed_error(&error, &env.embed.cache_dir))?;
    let model_load_ms = start.elapsed().as_millis() as u64;
    let options = embed::EmbedOptions {
        batch: choices
            .batch
            .unwrap_or(BatchSize::Fixed(DEFAULT_EMBED_BATCH_SIZE)),
        write_batch: choices.write_batch,
        sort_by_length: true,
    };
    let report = embed::embed_project_with(
        &mut context.store,
        embedder.as_mut(),
        request.force,
        &options,
        hooks,
    )?;
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let symbols = context.store.embedding_status().map_err(store_error)?.total;
    let trials: Vec<Value> = report
        .trials
        .iter()
        .map(|trial| {
            let mut object = Map::new();
            object.insert("batchSize".into(), json!(trial.batch_size));
            object.insert("elapsedMs".into(), json!(trial.elapsed_ms));
            object.insert("symbolsPerSecond".into(), json!(trial.symbols_per_second));
            if let Some(error) = &trial.error {
                object.insert("error".into(), json!(error));
            }
            Value::Object(object)
        })
        .collect();
    let t = report.timings;
    Ok(envelope(
        context,
        "embed",
        json!({
            "model": embedder.model(),
            "device": choices.device.name(),
            "dtype": embedder.dtype().name(),
            "dim": embedder.dimension(),
            "embedded": report.outcome.embedded,
            "reused": report.outcome.reused,
            "total": report.outcome.total,
            "batchSize": report.batch_size,
            "writeBatchSize": report.write_batch_size,
            "batchTrials": trials,
            "profile": request.profile,
            "timings": {
                "modelLoadMs": model_load_ms,
                "prepareMs": t.prepare_ms,
                "cacheMs": t.cache_ms,
                "tuneMs": t.tune_ms,
                "inferenceMs": t.inference_ms,
                "postProcessMs": t.post_process_ms,
                "writeMs": t.write_ms,
            },
            "elapsedMs": elapsed_ms,
        }),
        Vec::new(),
        json!({"indexedSymbols": symbols}),
    ))
}

/// Splits `--device` / `--dtype` / `--batch-size` values on commas and whitespace (`getFlagList`).
fn flag_list(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| {
            value
                .split(|c: char| c == ',' || c.is_whitespace())
                .map(js_trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn dedupe<T: PartialEq + Copy>(items: Vec<T>) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// `getEmbeddingSample`: evenly spaced symbol texts, shortest first.
fn embedding_sample(
    store: &Store,
    limit: usize,
    max_chars: usize,
) -> Result<Vec<String>, CliError> {
    let rows = store.all_embed_symbols().map_err(store_error)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let count = limit.max(1).min(rows.len());
    let mut sample: Vec<String> = (0..count)
        .map(|i| {
            let row = &rows[i * rows.len() / count];
            ace_core::embedding::build_embed_text(
                &row.kind,
                &row.name,
                &row.signature,
                row.doc_comment.as_deref(),
                &row.relative_path,
                max_chars,
            )
        })
        .collect();
    sample.sort_by_key(|text| text.encode_utf16().count());
    Ok(sample)
}

/// `cmdBenchmark`: times every device x dtype x batch size on one sample, without touching the
/// stored vectors. A combination that fails is a row with an `error`, not a command failure.
fn cmd_benchmark(
    context: &Context,
    request: &BenchmarkRequest,
    env: &RunEnv,
    loader: &dyn EmbedderLoader,
) -> Result<Envelope, CliError> {
    if !request.positionals.is_empty() {
        return Err(usage(BENCHMARK_USAGE));
    }
    let requested = match &request.model {
        Some(model) => Some(model.clone()),
        None => embed::load_embed_string_config(&context.root, "embedModel")?,
    };
    let model = if env.embed.fake {
        ace_core::embedding::FAKE_MODEL
    } else {
        resolve_embed_model(requested.as_deref(), env.embed.env_model.as_deref())
            .map_err(usage)?
            .name
    };
    let device_values = flag_list(&request.devices);
    let dtype_values = flag_list(&request.dtypes);
    let devices = if device_values.is_empty() {
        vec![embed::resolve_device(&context.root, None, &env.embed)?]
    } else {
        device_values
            .iter()
            .map(|value| {
                ace_core::embedding::resolve_embed_device(
                    Some(value),
                    env.embed.env_device.as_deref(),
                )
                .map_err(usage)
            })
            .collect::<Result<_, _>>()?
    };
    let dtypes = if dtype_values.is_empty() {
        vec![embed::resolve_dtype(&context.root, None, &env.embed)?]
    } else {
        dtype_values
            .iter()
            .map(|value| {
                ace_core::embedding::resolve_embed_dtype(
                    Some(value),
                    env.embed.env_dtype.as_deref(),
                )
                .map_err(usage)
            })
            .collect::<Result<_, _>>()?
    };
    let devices = dedupe(devices);
    let dtypes = dedupe(dtypes);
    let batch_values = flag_list(&request.batch_sizes);
    let batch_values: Vec<String> = if batch_values.is_empty() {
        ["1", "32", "64", "128", "256"].map(String::from).to_vec()
    } else {
        batch_values
    };
    let mut batch_sizes: Vec<usize> = Vec::new();
    for value in &batch_values {
        batch_sizes.push(
            ace_core::embedding::parse_positive_integer(value, "Benchmark batch size")
                .map_err(usage)?,
        );
    }
    batch_sizes.sort_unstable();
    batch_sizes.dedup();
    let sample_size = match &request.sample_size {
        Some(value) => ace_core::embedding::parse_positive_integer(value, "Benchmark sample size")
            .map_err(usage)?,
        None => 1024,
    };
    let max_chars = if env.embed.fake {
        ace_core::embedding::FAKE_MAX_CHARS
    } else {
        resolve_embed_model(Some(model), None)
            .map_err(usage)?
            .max_chars
    };
    let largest = batch_sizes.last().copied().unwrap_or(1);
    let sample = embedding_sample(&context.store, sample_size.max(largest), max_chars)?;
    if sample.is_empty() {
        return Err(CliError::new(
            ErrorCode::NotFound,
            "No indexed symbols are available to benchmark.",
        ));
    }

    struct Row {
        device: &'static str,
        dtype: &'static str,
        batch_size: usize,
        load_ms: f64,
        elapsed_ms: f64,
        per_second: f64,
        error: Option<String>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for device in &devices {
        for dtype in &dtypes {
            let load_start = std::time::Instant::now();
            let loaded = loader.load(&LoadRequest {
                model,
                fake: env.embed.fake,
                allow_download: true,
                cache_dir: &env.embed.cache_dir,
                threads: env.embed.threads,
                device: *device,
                dtype: *dtype,
                on_download: None,
            });
            let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;
            let mut embedder = match loaded {
                Ok(embedder) => embedder,
                Err(error) => {
                    for &batch_size in &batch_sizes {
                        rows.push(Row {
                            device: device.name(),
                            dtype: dtype.name(),
                            batch_size,
                            load_ms,
                            elapsed_ms: 0.0,
                            per_second: 0.0,
                            error: Some(error.message()),
                        });
                    }
                    continue;
                }
            };
            let warm = &sample[..sample.len().min(8)];
            if let Err(error) = embedder.embed_documents(warm) {
                for &batch_size in &batch_sizes {
                    rows.push(Row {
                        device: device.name(),
                        dtype: dtype.name(),
                        batch_size,
                        load_ms,
                        elapsed_ms: 0.0,
                        per_second: 0.0,
                        error: Some(error.message()),
                    });
                }
                continue;
            }
            for &batch_size in &batch_sizes {
                let started = std::time::Instant::now();
                let run: Result<(), EmbedError> = sample
                    .chunks(batch_size)
                    .try_for_each(|chunk| embedder.embed_documents(chunk).map(|_| ()));
                let wall = started.elapsed().as_secs_f64() * 1000.0;
                rows.push(match run {
                    Ok(()) => {
                        let elapsed = wall.max(0.01);
                        Row {
                            device: device.name(),
                            dtype: dtype.name(),
                            batch_size,
                            load_ms,
                            elapsed_ms: elapsed,
                            per_second: sample.len() as f64 * 1000.0 / elapsed,
                            error: None,
                        }
                    }
                    Err(error) => Row {
                        device: device.name(),
                        dtype: dtype.name(),
                        batch_size,
                        load_ms,
                        elapsed_ms: wall,
                        per_second: 0.0,
                        error: Some(error.message()),
                    },
                });
            }
        }
    }
    let best = rows
        .iter()
        .filter(|row| row.error.is_none())
        .fold(None::<&Row>, |winner, row| match winner {
            Some(w) if w.per_second >= row.per_second => Some(w),
            _ => Some(row),
        });
    let results: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut object = Map::new();
            object.insert("device".into(), json!(row.device));
            object.insert("dtype".into(), json!(row.dtype));
            object.insert("batchSize".into(), json!(row.batch_size));
            object.insert("modelLoadMs".into(), json!(row.load_ms));
            object.insert("elapsedMs".into(), json!(row.elapsed_ms));
            object.insert("symbolsPerSecond".into(), json!(row.per_second));
            if let Some(error) = &row.error {
                object.insert("error".into(), json!(error));
            }
            Value::Object(object)
        })
        .collect();
    let mut data = Map::new();
    data.insert("model".into(), json!(model));
    data.insert("sampleSize".into(), json!(sample.len()));
    data.insert("results".into(), Value::Array(results));
    if let Some(best) = best {
        data.insert(
            "recommended".into(),
            json!({
                "device": best.device,
                "dtype": best.dtype,
                "batchSize": best.batch_size,
                "symbolsPerSecond": best.per_second,
            }),
        );
    }
    Ok(envelope(
        context,
        "benchmark",
        Value::Object(data),
        Vec::new(),
        json!({}),
    ))
}

// ── ls ───────────────────────────────────────────────────────────

fn cmd_ls(context: &Context, request: &LsRequest) -> Result<Envelope, CliError> {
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

// ── stats ────────────────────────────────────────────────────────

fn language_key(relative_path: &str) -> String {
    let name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    match name.rfind('.') {
        Some(dot) if dot + 1 < name.len() => name[dot + 1..].to_string(),
        _ => "?".to_string(),
    }
}

fn cmd_stats(context: &Context) -> Result<Envelope, CliError> {
    let stats = context.store.stats().map_err(store_error)?;
    let vectors = context.store.embedding_status().map_err(store_error)?;
    let savings_pct = if stats.total_tokens > 0 {
        js_round((1.0 - stats.signature_tokens as f64 / stats.total_tokens as f64) * 100.0) as i64
    } else {
        0
    };
    let mut counts: Vec<(String, u64)> = Vec::new();
    for path in &stats.relative_paths {
        let key = language_key(path);
        match counts.iter_mut().find(|(extension, _)| *extension == key) {
            Some((_, count)) => *count += 1,
            None => counts.push((key, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| compare_code_points(&a.0, &b.0)));
    let languages: Vec<Value> = counts
        .into_iter()
        .map(|(extension, files)| json!({"extension": extension, "files": files}))
        .collect();
    let data = json!({
        "project": context.root.to_string_lossy(),
        "indexedFiles": stats.files,
        "totalSymbols": stats.symbols,
        "fullReadTokens": stats.total_tokens,
        "signatureTokens": stats.signature_tokens,
        "savingsPct": savings_pct,
        "languages": languages,
        "parsedFiles": stats.files - stats.raw_files,
        "rawFiles": stats.raw_files,
        "rawFileTokens": stats.raw_file_tokens,
        "vectors": {
            "model": vectors.model,
            "dtype": vectors.dtype,
            "dim": vectors.dim,
            "embedded": vectors.embedded,
            "total": vectors.total,
        },
    });
    Ok(envelope(
        context,
        "stats",
        data,
        Vec::new(),
        json!({
            "indexedFiles": stats.files,
            "indexedSymbols": stats.symbols,
            "cacheElapsedMs": context.init.elapsed_ms,
        }),
    ))
}

// ── inspect ──────────────────────────────────────────────────────

const INSPECT_USAGE: &str = "Usage: ace inspect <file> [--level L0|L1|L2|L3] [--symbols a,b | --symbol a --symbol b] [--kinds class,method,property] [--json] [--quiet] [--root path]";

fn cmd_inspect(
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

    // Everything past validation is reported as an internal error, as `cmdInspect` does.
    let inspected = (|| -> Result<(String, Value, u32), CliError> {
        let validated = indexer::validate_file(
            &context.root,
            &mut context.store,
            &resolved,
            hooks,
            &env.index,
        )?;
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

// ── debug dump-index ─────────────────────────────────────────────

/// `ace debug dump-index`: brings the index up to date, then returns the `ace-index-dump/1` text
/// of `scripts/dump-index.mjs` (header line, then one JSON line per file in code-point path order).
pub fn dump_index(
    request: &Request,
    cwd: &Path,
    env: &RunEnv,
    hooks: &mut dyn IndexHooks,
) -> Result<String, CliError> {
    let context = open_context(request, cwd, env, hooks, true)?;
    let mut lines: Vec<String> = Vec::new();
    let mut failure: Option<String> = None;
    context
        .store
        .for_each_file(&mut |file| {
            let symbols: Vec<Value> = file
                .symbols
                .iter()
                .map(|symbol| {
                    json!({
                        "name": symbol.name,
                        "kind": symbol.kind.as_str(),
                        "lineStart": symbol.line_start,
                        "lineEnd": symbol.line_end,
                        "docComment": symbol.doc_comment,
                        "signature": symbol.signature,
                        "tokens": symbol.tokens,
                        "signatureTokens": symbol.signature_tokens,
                        "children": symbol.children,
                        "exported": symbol.exported,
                        "parent": symbol.parent,
                    })
                })
                .collect();
            let imports: Vec<Value> = file
                .imports
                .iter()
                .map(|import| {
                    let bindings = match &import.bindings {
                        Some(bindings) => serde_json::to_value(bindings).unwrap_or_else(|error| {
                            failure = Some(error.to_string());
                            Value::Null
                        }),
                        None => json!([]),
                    };
                    json!({
                        "source": import.source,
                        "names": import.names,
                        "bindings": bindings,
                        "line": import.line,
                    })
                })
                .collect();
            let refs: Vec<Value> = file
                .references
                .iter()
                .map(|reference| {
                    json!({
                        "kind": serde_json::to_value(reference.kind).unwrap_or(Value::Null),
                        "name": reference.name,
                        "line": reference.line,
                        "column": reference.column,
                        "source": reference.source,
                        "contextSymbol": reference.context_symbol,
                    })
                })
                .collect();
            lines.push(
                json!({
                    "path": file.relative_path,
                    "tokens": file.total_tokens,
                    "symbols": symbols,
                    "imports": imports,
                    "refs": refs,
                })
                .to_string(),
            );
        })
        .map_err(store_error)?;
    if let Some(message) = failure {
        return Err(internal(message));
    }
    let mut out = json!({"format": "ace-index-dump/1", "files": lines.len()}).to_string();
    out.push('\n');
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_follows_parse_int() {
        deviation::scoped(deviation::ALL, max_follows_parse_int_oracle);
    }

    fn max_follows_parse_int_oracle() {
        assert_eq!(parse_max(None, 20).ok(), Some(20));
        assert_eq!(parse_max(Some(""), 20).ok(), Some(20));
        assert_eq!(parse_max(Some(""), 5).ok(), Some(5));
        assert_eq!(parse_max(Some("5"), 20).ok(), Some(5));
        assert_eq!(parse_max(Some(" 7x"), 20).ok(), Some(7));
        assert!(parse_max(Some("0"), 5).is_err());
        assert!(parse_max(Some("-3"), 20).is_err());
        assert_eq!(
            parse_max(Some("abc"), 20).err().map(|e| e.message),
            Some("Invalid --max value: abc".to_string())
        );
    }

    /// Deviation `A50`: only all-digit positive values; `--max=` is an error, absent falls back.
    #[test]
    fn max_must_be_a_positive_integer_under_a50() {
        let only = deviation::ALL & !Deviation::A50.bit();
        deviation::scoped(only, || {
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
        });
        // Fires only where the oracle would have accepted the value.
        let fires = |raw: &str| {
            deviation::capture(|| deviation::scoped(only, || parse_max(Some(raw), 20)))
                .1
                .len()
        };
        assert_eq!(fires("3x"), 1);
        assert_eq!(fires(""), 1);
        assert_eq!(fires("+3"), 1);
        assert_eq!(fires("abc"), 0);
        assert_eq!(fires("0"), 0);
        assert_eq!(fires("3"), 0);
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

    #[test]
    fn language_keys_follow_the_oracle() {
        assert_eq!(language_key("src/a.ts"), "ts");
        assert_eq!(language_key("src/Makefile"), "?");
        assert_eq!(language_key("x."), "?");
        assert_eq!(language_key(".env"), "env");
    }
}
