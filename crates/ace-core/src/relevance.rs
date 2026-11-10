//! Query and path relevance helpers (`src/relevance.ts`, `index-store.ts:183-195`).
//! Contract: `plans/rust-port/contracts/core-text.md`. Packet P1.

/// Tokens of a query, as the oracle builds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryTerms {
    pub raw_query: String,
    pub normalized_raw_query: String,
    pub raw_tokens: Vec<String>,
    pub semantic_tokens: Vec<String>,
}

pub fn normalize_text(text: &str) -> String {
    let _ = text;
    unimplemented!("packet P1")
}
pub fn normalize_path(text: &str) -> String {
    let _ = text;
    unimplemented!("packet P1")
}
pub fn last_qualified_segment(text: &str) -> &str {
    let _ = text;
    unimplemented!("packet P1")
}
pub fn last_path_segment(text: &str) -> String {
    let _ = text;
    unimplemented!("packet P1")
}
pub fn escape_like_pattern(text: &str) -> String {
    let _ = text;
    unimplemented!("packet P1")
}
pub fn tokenize_text(text: &str) -> Vec<String> {
    let _ = text;
    unimplemented!("packet P1")
}
pub fn required_semantic_hits(total_tokens: usize) -> usize {
    let _ = total_tokens;
    unimplemented!("packet P1")
}
pub fn path_prefix_similarity(a: Option<&str>, b: Option<&str>) -> usize {
    let _ = (a, b);
    unimplemented!("packet P1")
}
pub fn build_query_terms(query: &str) -> QueryTerms {
    let _ = query;
    unimplemented!("packet P1")
}
/// Tokens of `tokens` that match `text` (exact word, or prefix when the token has 4 or more characters).
pub fn matching_words(tokens: &[String], text: &str) -> Vec<String> {
    let _ = (tokens, text);
    unimplemented!("packet P1")
}
