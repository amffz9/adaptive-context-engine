//! Extraction (boundary part: tree-sitter). Calls nothing but `ace-core`.
//!
//! Skeleton only. Milestone 1 adds the first language specs; see `plans/rust-port/00-overview.md`.

use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};

/// What one file yields. `total_tokens` is the whole file's token estimate.
#[derive(Debug, Clone, PartialEq)]
pub struct Extraction {
    pub total_tokens: u32,
    pub symbols: Vec<SymbolInfo>,
    pub imports: Vec<ImportInfo>,
    pub references: Vec<ReferenceInfo>,
}

/// Extracts a file's symbols, imports and references.
///
/// `extension` is the lower-case extension without the dot. Returns `None` for an extension no
/// language spec claims.
pub fn extract(extension: &str, text: &str) -> Option<Extraction> {
    let _ = (extension, text);
    unimplemented!("milestone 1: extraction")
}
