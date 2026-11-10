//! Rendering one file at detail levels L0 to L3. Pure. Packet P7.
//! Contract: `plans/rust-port/contracts/inspect-render.md`.

use ace_core::{FileIndex, RetrievalLevel, SymbolKind};

/// Renders `file` (symbols and imports loaded) with its `source` text.
pub fn render(
    level: RetrievalLevel,
    file: &FileIndex,
    source: &str,
    symbols: &[String],
    kinds: &[SymbolKind],
) -> String {
    let _ = (level, file, source, symbols, kinds);
    unimplemented!("packet P7")
}
