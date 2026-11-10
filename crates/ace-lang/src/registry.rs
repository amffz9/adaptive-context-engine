//! Language registry and the `extract` entry point. Packet P3 (unit A).
//! Contract: `plans/rust-port/contracts/extraction.md`. Oracle: `parser.ts:2187-2220` (`parseFile`).

use std::cell::RefCell;

use ace_core::extensions::C_FAMILY_EXTENSIONS;
use ace_core::{ImportInfo, ReferenceInfo, SymbolInfo};
use tree_sitter::{Language, Parser};

use crate::macros::{MacroRule, strip_macros};
use crate::references::extract_imports_and_references;
use crate::signatures::cap_signature;
use crate::symbols::{attach_child_symbols, extract_symbols};
use crate::tree::Ctx;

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

impl LanguageId {
    fn grammar(self) -> Option<Language> {
        match self {
            LanguageId::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            LanguageId::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            LanguageId::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            LanguageId::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
            LanguageId::Json => Some(tree_sitter_json::LANGUAGE.into()),
            LanguageId::RawText => None,
        }
    }

    fn slot(self) -> usize {
        match self {
            LanguageId::JavaScript => 0,
            LanguageId::TypeScript => 1,
            LanguageId::Tsx => 2,
            LanguageId::Cpp => 3,
            LanguageId::Json => 4,
            LanguageId::RawText => 5,
        }
    }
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
    Some(match extension {
        "js" | "jsx" | "mjs" | "cjs" => LanguageId::JavaScript,
        "ts" => LanguageId::TypeScript,
        "tsx" => LanguageId::Tsx,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "h" => LanguageId::Cpp,
        "json" => LanguageId::Json,
        "sql" | "yaml" | "yml" => LanguageId::RawText,
        _ => return None,
    })
}

/// True when [`language_for_extension`] is `Some`.
pub fn has_language(extension: &str) -> bool {
    language_for_extension(extension).is_some()
}

thread_local! {
    /// One parser per language per thread, created on first use.
    static PARSERS: RefCell<[Option<Parser>; 6]> = const { RefCell::new([None, None, None, None, None, None]) };
}

/// node-tree-sitter hands the parser at most 32,767 UTF-16 units per read (a 32 KiB buffer, one
/// unit reserved by N-API for a terminator). The chunking is observable: a surrogate pair split
/// across a chunk boundary is decoded as two lone surrogates, which changes the tree. Reads
/// therefore use the same chunk size.
const ORACLE_CHUNK_UNITS: usize = 32 * 1024 - 1;

fn parse(language: LanguageId, units: &[u16]) -> Option<tree_sitter::Tree> {
    let grammar = language.grammar()?;
    PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        let slot = &mut parsers[language.slot()];
        if slot.is_none() {
            let mut parser = Parser::new();
            parser.set_language(&grammar).ok()?;
            *slot = Some(parser);
        }
        let parser = slot.as_mut()?;
        parser.reset();
        let len = units.len();
        parser.parse_utf16_le_with_options(
            &mut |offset, _| {
                let end = len.min(offset.saturating_add(ORACLE_CHUNK_UNITS));
                units.get(offset..end).unwrap_or_default()
            },
            None,
            None,
        )
    })
}

/// Extracts one file. `None` for an extension with no language. `macro_rules` apply only to C-family
/// extensions and only when non-empty.
pub fn extract(extension: &str, text: &str, macro_rules: &[MacroRule]) -> Option<Extraction> {
    let language = language_for_extension(extension)?;
    if matches!(language, LanguageId::RawText | LanguageId::Json) {
        // Raw text has no grammar; no table entry matches a JSON node type.
        return Some(Extraction::default());
    }
    let stripped;
    let content = if !macro_rules.is_empty() && C_FAMILY_EXTENSIONS.contains(&extension) {
        stripped = strip_macros(text, macro_rules);
        stripped.as_str()
    } else {
        text
    };
    let ctx = Ctx::new(content);
    let Some(tree) = parse(language, &ctx.units) else {
        return Some(Extraction::default());
    };
    let root = tree.root_node();
    let mut symbols = extract_symbols(&ctx, root, None, false, None);
    attach_child_symbols(&mut symbols);
    let symbols: Vec<SymbolInfo> = symbols.into_iter().map(cap_signature).collect();
    let (imports, references) = extract_imports_and_references(&ctx, root, &symbols);
    Some(Extraction {
        symbols,
        imports,
        references,
    })
}
