//! Search, locate and references ranking. Pure over in-memory rows. Packet P6.
//! Contract: `plans/rust-port/contracts/ranking.md`.

use ace_core::{FileIndex, ReferenceInfo, SymbolInfo, SymbolKind};

/// A declaration-style query such as `class Asset` or `Component::Select`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub kinds: Vec<SymbolKind>,
    pub name: String,
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RankOptions {
    pub exact: bool,
    pub kinds: Vec<SymbolKind>,
    pub from: Option<String>,
    pub max: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scored {
    pub score: i64,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    pub relative_path: String,
    pub symbol: SymbolInfo,
    pub score: i64,
    pub reasons: Vec<String>,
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

/// One definition.
#[derive(Debug, Clone, PartialEq)]
pub struct DefinitionEntry {
    pub relative_path: String,
    pub symbol: SymbolInfo,
    pub score: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Grouped {
    pub definitions: Vec<DefinitionEntry>,
    pub exports: Vec<RefEntry>,
    pub imports: Vec<RefEntry>,
    pub usages: Vec<RefEntry>,
    pub members: Vec<RefEntry>,
}

pub fn parse_search_intent(query: &str) -> Option<Intent> {
    let _ = query;
    unimplemented!("packet P6")
}

/// Scores one symbol against the query, or `None` when it is not a match.
pub fn score_symbol(
    relative_path: &str,
    symbol: &SymbolInfo,
    file_symbols: &[SymbolInfo],
    query: &str,
    owner: Option<&str>,
    options: &RankOptions,
) -> Option<Scored> {
    let _ = (relative_path, symbol, file_symbols, query, owner, options);
    unimplemented!("packet P6")
}

/// Ranks candidate files' symbols; sorted, truncated to `options.max`.
pub fn rank_symbols(files: &[FileIndex], query: &str, options: &RankOptions) -> Vec<SearchResult> {
    let _ = (files, query, options);
    unimplemented!("packet P6")
}

/// Scores one path for `locate`.
pub fn score_file(path: &str, query: &str, options: &RankOptions) -> Option<Scored> {
    let _ = (path, query, options);
    unimplemented!("packet P6")
}

/// Ranks paths for `locate`; sorted, truncated to `options.max`.
pub fn rank_files(paths: &[String], query: &str, options: &RankOptions) -> Vec<LocateResult> {
    let _ = (paths, query, options);
    unimplemented!("packet P6")
}

/// Groups and orders definitions and references for `refs`. `symbols` are `(relative_path, symbol)`;
/// `references` are `(row_id, relative_path, reference)` from both the name and the source query
/// (duplicates by `row_id` merged here).
pub fn rank_references(
    symbols: &[(String, SymbolInfo)],
    references: &[(i64, String, ReferenceInfo)],
    query: &str,
    options: &RankOptions,
) -> Grouped {
    let _ = (symbols, references, query, options);
    unimplemented!("packet P6")
}
