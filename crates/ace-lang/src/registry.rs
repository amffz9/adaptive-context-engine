//! Language registry and the `extract` entry point. Packet P3.
//! Contract: `plans/rust-port/contracts/extraction.md`.

use crate::macros::MacroRule;
use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};

/// The languages this build can extract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LanguageId {
    JavaScript,
    TypeScript,
    Tsx,
    Cpp,
    Json,
    /// `sql`, `yaml`, `yml`: indexed as files, never any symbols.
    RawText,
}

/// What one file yields.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Extraction {
    pub symbols: Vec<SymbolInfo>,
    pub imports: Vec<ImportInfo>,
    pub references: Vec<ReferenceInfo>,
}

/// The language for a lower-case extension without the dot, or `None`.
pub fn language_for_extension(extension: &str) -> Option<LanguageId> {
    let _ = extension;
    unimplemented!("packet P3")
}

/// True when [`language_for_extension`] is `Some`.
pub fn has_language(extension: &str) -> bool {
    language_for_extension(extension).is_some()
}

/// Extracts one file. `None` for an extension with no language. `macro_rules` apply only to C-family
/// extensions and only when non-empty.
pub fn extract(extension: &str, text: &str, macro_rules: &[MacroRule]) -> Option<Extraction> {
    let _ = (extension, text, macro_rules);
    unimplemented!("packet P3")
}
