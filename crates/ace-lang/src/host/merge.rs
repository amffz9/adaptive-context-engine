//! Combines the host's own records with each region language's extraction.

use ace_core::{ReferenceKind, SymbolInfo};

use crate::registry::Extraction;

/// Every record of `host` and `parts`, in line order. Records on one line keep input order (host
/// first, then `parts` in order), so each part's own order is kept exactly. A Usage or Member
/// reference that its language gave no enclosing symbol takes the innermost of `scopes` (Svelte
/// snippets: the host symbols that enclose markup code) whose lines hold it.
pub(super) fn merge(host: Extraction, parts: Vec<Extraction>, scopes: &[SymbolInfo]) -> Extraction {
    let mut merged = host;
    for part in parts {
        merged.symbols.extend(part.symbols);
        merged.imports.extend(part.imports);
        merged.references.extend(part.references);
    }
    merged.symbols.sort_by_key(|symbol| symbol.line_start);
    merged.imports.sort_by_key(|import| import.line);
    merged.references.sort_by_key(|reference| reference.line);
    for reference in &mut merged.references {
        if reference.context_symbol.is_some()
            || !matches!(reference.kind, ReferenceKind::Usage | ReferenceKind::Member)
        {
            continue;
        }
        reference.context_symbol =
            innermost(scopes, reference.line).map(|symbol| symbol.name.clone());
    }
    merged
}

/// The symbol with the fewest lines that holds `line`; the later one in order on a tie.
fn innermost(symbols: &[SymbolInfo], line: u32) -> Option<&SymbolInfo> {
    symbols
        .iter()
        .filter(|symbol| symbol.line_start <= line && line <= symbol.line_end)
        .rev()
        .min_by_key(|symbol| symbol.line_end - symbol.line_start)
}
